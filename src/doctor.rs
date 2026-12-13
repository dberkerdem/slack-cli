use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::config::AppConfig;
use crate::policy::{ReadPolicy, WritePolicy};
use crate::session::{KeychainSource, SlackSession, slack_data_root_from};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub error_count: usize,
    pub warn_count: usize,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn from_checks(checks: Vec<DoctorCheck>) -> Self {
        let error_count = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Error)
            .count();
        let warn_count = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count();
        Self {
            ok: error_count == 0,
            error_count,
            warn_count,
            checks,
        }
    }
}

/// Report for when slack.toml cannot be loaded, so doctor still explains why.
pub fn config_error_report(err: &crate::error::SlackError) -> DoctorReport {
    DoctorReport::from_checks(vec![DoctorCheck {
        name: "config".into(),
        status: CheckStatus::Error,
        detail: err.message.clone(),
        hint: err.hint.clone(),
    }])
}

pub fn run_doctor(
    cfg: &AppConfig,
    policy: &WritePolicy,
    read_policy: &ReadPolicy,
    user_home: Option<&Path>,
    keychain: &KeychainSource,
    sessions_result: crate::error::Result<Vec<SlackSession>>,
) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. Config file
    if cfg.config_loaded {
        checks.push(DoctorCheck {
            name: "config".into(),
            status: CheckStatus::Ok,
            detail: format!("loaded {}", cfg.paths.config_file.display()),
            hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            name: "config".into(),
            status: CheckStatus::Ok,
            detail: format!(
                "using defaults ({} not created yet)",
                cfg.paths.config_file.display()
            ),
            hint: Some("Run 'slack config init' to materialize slack.toml.".into()),
        });
    }

    // 2. Cache dir
    let cache_dir = &cfg.paths.cache_dir;
    if cache_dir.is_dir() {
        let count = fs::read_dir(cache_dir)
            .map(|rd| rd.filter_map(|e| e.ok()).count())
            .unwrap_or(0);
        checks.push(DoctorCheck {
            name: "cache_dir".into(),
            status: CheckStatus::Ok,
            detail: format!("{} ({count} file(s))", cache_dir.display()),
            hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            name: "cache_dir".into(),
            status: CheckStatus::Ok,
            detail: format!("{} (will be created on demand)", cache_dir.display()),
            hint: None,
        });
    }

    // 3. Slack desktop data directory
    let resolved_slack_dir = match cfg.paths.slack_data_dir.as_deref() {
        Some(dir) if dir.is_dir() => Ok(dir.to_path_buf()),
        Some(dir) => Err(format!(
            "configured paths.slack_data_dir does not exist: {}",
            dir.display()
        )),
        None => match user_home {
            Some(home) => slack_data_root_from(home).map_err(|e| e.message),
            None => Err("HOME not set; cannot locate Slack desktop directory".into()),
        },
    };
    match resolved_slack_dir {
        Ok(dir) => {
            let cookies_ok = dir.join("Cookies").is_file();
            if cookies_ok {
                checks.push(DoctorCheck {
                    name: "slack_data_dir".into(),
                    status: CheckStatus::Ok,
                    detail: format!("{} (Cookies DB present)", dir.display()),
                    hint: None,
                });
            } else {
                checks.push(DoctorCheck {
                    name: "slack_data_dir".into(),
                    status: CheckStatus::Warn,
                    detail: format!("{} (Cookies DB missing)", dir.display()),
                    hint: Some("Open the macOS Slack desktop app and sign in.".into()),
                });
            }
        }
        Err(msg) => checks.push(DoctorCheck {
            name: "slack_data_dir".into(),
            status: CheckStatus::Error,
            detail: msg,
            hint: Some(
                "Install/sign into Slack desktop or configure paths.slack_data_dir in slack.toml."
                    .into(),
            ),
        }),
    }

    // 4. Keychain program
    let kc_path = Path::new(keychain.program);
    if kc_path.is_file() {
        checks.push(DoctorCheck {
            name: "keychain".into(),
            status: CheckStatus::Ok,
            detail: format!("{} available", keychain.program),
            hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            name: "keychain".into(),
            status: CheckStatus::Error,
            detail: format!("{} not found", keychain.program),
            hint: Some("macOS /usr/bin/security is required to decrypt Slack cookies.".into()),
        });
    }

    // 5. Live session check
    match sessions_result {
        Ok(sessions) if !sessions.is_empty() => {
            let names: Vec<String> = sessions
                .iter()
                .map(|s| format!("{} ({}, @{})", s.team, s.team_id, s.user))
                .collect();
            checks.push(DoctorCheck {
                name: "session".into(),
                status: CheckStatus::Ok,
                detail: format!("{} workspace(s): {}", sessions.len(), names.join(", ")),
                hint: None,
            });
        }
        Ok(_) => checks.push(DoctorCheck {
            name: "session".into(),
            status: CheckStatus::Error,
            detail: "no active Slack sessions found".into(),
            hint: Some("Open the Slack desktop app and ensure you are signed in.".into()),
        }),
        Err(err) => checks.push(DoctorCheck {
            name: "session".into(),
            status: CheckStatus::Error,
            detail: err.message,
            hint: err.hint,
        }),
    }

    // 6. Write safety policy summary
    let mode = if policy.read_only {
        "locked read-only"
    } else if policy.allow_write {
        "write-enabled"
    } else {
        "read-only (default)"
    };
    let channels_note = policy
        .allowed_channels
        .as_deref()
        .map(|c| format!(", channels={c}"))
        .unwrap_or_default();
    checks.push(DoctorCheck {
        name: "policy".into(),
        status: CheckStatus::Ok,
        detail: format!("{mode}{channels_note}"),
        hint: None,
    });

    // 7. Read guards summary
    let dms_state = if read_policy.allow_dms {
        "allowed"
    } else {
        "blocked"
    };
    checks.push(DoctorCheck {
        name: "read_policy".into(),
        status: CheckStatus::Ok,
        detail: format!(
            "dms={dms_state}, private_channels={}, external_channels={}",
            read_policy.private_channels.describe(),
            read_policy.external_channels.describe(),
        ),
        hint: None,
    });

    DoctorReport::from_checks(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigEnv;
    use crate::error::SlackError;

    #[test]
    fn doctor_reports_ok_warn_and_error_states() {
        let root = std::env::temp_dir().join(format!("slack-doc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let slack_dir = home.join("Library/Application Support/Slack");
        let cache_dir = home.join(".cache/slack");
        fs::create_dir_all(&slack_dir).unwrap();
        fs::create_dir_all(&cache_dir).unwrap();
        fs::write(slack_dir.join("Cookies"), b"placeholder").unwrap();

        let env = ConfigEnv {
            home: Some(home.clone()),
            slack_home: Some(root.join("slack-home")),
            slack_config: None,
            slack_cache_dir: None,
        };
        let cfg = AppConfig::load_from_env(&env).unwrap();
        let kc = KeychainSource {
            program: "/bin/sh",
            args: &[],
        };
        let sess = SlackSession {
            token: "xoxc-t".into(),
            cookie: "xoxd-c".into(),
            team_id: "T01".into(),
            user_id: "U01".into(),
            team: "acme".into(),
            user: "alice".into(),
            url: "https://acme.slack.com/".into(),
            unverified_error: None,
        };

        let report = run_doctor(
            &cfg,
            &WritePolicy::default(),
            &ReadPolicy::default(),
            Some(&home),
            &kc,
            Ok(vec![sess]),
        );
        assert!(report.ok);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.warn_count, 0);
        let read_check = report
            .checks
            .iter()
            .find(|c| c.name == "read_policy")
            .expect("read_policy check");
        assert_eq!(
            read_check.detail,
            "dms=blocked, private_channels=none, external_channels=none"
        );

        // Missing Cookies DB produces a warning
        let _ = fs::remove_file(slack_dir.join("Cookies"));
        let warn_rep = run_doctor(
            &cfg,
            &WritePolicy::from_flags_and_env(true, false, Some("!C01"), None, None, None),
            &ReadPolicy::default(),
            Some(&home),
            &kc,
            Ok(vec![SlackSession {
                token: "x".into(),
                cookie: "c".into(),
                team_id: "T01".into(),
                user_id: "U01".into(),
                team: "acme".into(),
                user: "alice".into(),
                url: "https://acme.slack.com/".into(),
                unverified_error: None,
            }]),
        );
        assert!(warn_rep.ok);
        assert_eq!(warn_rep.warn_count, 1);

        // Missing keychain & failed session produce errors
        let bad_kc = KeychainSource {
            program: "/nonexistent/security",
            args: &[],
        };
        let err_rep = run_doctor(
            &cfg,
            &WritePolicy::default(),
            &ReadPolicy::default(),
            None,
            &bad_kc,
            Err(SlackError::auth("no auth", None)),
        );
        assert!(!err_rep.ok);
        assert!(err_rep.error_count >= 2);

        let _ = fs::remove_dir_all(&root);
    }
}
