use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;

/// Structured JSON report payload for schedulers, dashboards, and automation wrappers.
#[derive(Debug, Clone, Serialize)]
pub struct TaskReport {
    pub status: String,
    pub summary: String,
    pub items: Vec<ReportItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReportItem {
    pub label: String,
    pub value: String,
    pub level: String,
}

/// Write a JSON report atomically to `path`.
pub fn write_report_to_path(path: &Path, report: &TaskReport) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(report)? + "\n")?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Write a JSON report if `--report-file` was passed or `SLACK_REPORT_FILE` is set and non-empty.
pub fn write_report_if_configured(explicit_path: Option<&Path>, report: &TaskReport) -> Result<()> {
    let resolved: Option<PathBuf> = explicit_path
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("SLACK_REPORT_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });
    let Some(path) = resolved else {
        return Ok(());
    };
    write_report_to_path(&path, report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_task_report_atomically() {
        let dir = std::env::temp_dir().join(format!("slack-report-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("nested/report.json");
        let report = TaskReport {
            status: "ok".into(),
            summary: "all checks passed".into(),
            items: vec![ReportItem {
                label: "session".into(),
                value: "1 workspace".into(),
                level: "info".into(),
            }],
        };
        write_report_to_path(&path, &report).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["items"][0]["label"], "session");
        let _ = fs::remove_dir_all(&dir);
    }
}
