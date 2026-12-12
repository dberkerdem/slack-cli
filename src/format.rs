use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::error::{Result, SlackError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryLimit {
    Count(usize),
    Duration { oldest: String, latest: String },
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format a Slack ts ("1733900000.123456") or Unix seconds as UTC ISO-8601 ("YYYY-MM-DDTHH:MM:SSZ").
pub fn ts_to_iso(ts: &str) -> String {
    let secs = ts
        .split('.')
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    unix_to_iso(secs)
}

pub fn unix_to_iso(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn is_valid_ymd(y: i64, m: u32, d: u32) -> bool {
    if !(1..=12).contains(&m) || d == 0 {
        return false;
    }
    let days = days_from_civil(y, m, d);
    civil_from_days(days) == (y, m, d)
}

fn subtract_months(y: i64, m: u32, d: u32, months: i64) -> (i64, u32, u32) {
    let total_months = y * 12 + i64::from(m - 1) - months;
    let ny = total_months.div_euclid(12);
    let nm = (total_months.rem_euclid(12) + 1) as u32;
    let mut nd = d;
    while !is_valid_ymd(ny, nm, nd) && nd > 1 {
        nd -= 1;
    }
    (ny, nm, nd)
}

/// Parse a Slack ts, relative window ("30m", "6h", "7d", "2w"), or YYYY-MM-DD date into a Slack ts string.
pub fn parse_time_arg(input: &str, now_secs: u64) -> Result<String> {
    let s = input.trim();
    if s.is_empty() {
        return Err(SlackError::usage("empty time value", None));
    }
    // Raw Unix/Slack timestamp: digits with optional .digits
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && s.bytes().any(|b| b.is_ascii_digit())
        && s.matches('.').count() <= 1
    {
        return Ok(s.to_string());
    }
    // Relative duration: e.g. 30m, 6h, 7d, 2w
    if let Some((num_part, unit)) = split_unit(s)
        && let Ok(n) = num_part.parse::<u64>()
    {
        let mult = match unit {
            "s" => Some(1),
            "m" => Some(60),
            "h" => Some(3600),
            "d" => Some(86_400),
            "w" => Some(7 * 86_400),
            _ => None,
        };
        if let Some(m) = mult {
            let target = now_secs.saturating_sub(n.saturating_mul(m));
            return Ok(format!("{target}.000000"));
        }
    }
    // YYYY-MM-DD (UTC midnight)
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() == 3
        && let (Ok(y), Ok(m), Ok(d)) = (
            parts[0].parse::<i64>(),
            parts[1].parse::<u32>(),
            parts[2].parse::<u32>(),
        )
        && is_valid_ymd(y, m, d)
    {
        let secs = days_from_civil(y, m, d) * 86_400;
        return Ok(format!("{secs}.000000"));
    }
    Err(SlackError::usage(
        format!("cannot parse time '{input}'"),
        Some(
            "Use a Slack ts (1733900000.000000), relative duration (30m, 6h, 7d, 2w), or YYYY-MM-DD."
                .into(),
        ),
    ))
}

/// Splits "30m" into ("30", "m") on a char boundary; None for one-char input.
fn split_unit(s: &str) -> Option<(&str, &str)> {
    let (idx, _) = s.char_indices().last()?;
    (idx > 0).then(|| s.split_at(idx))
}

/// Parse history/thread `--limit` which accepts either a numeric message count ("50")
/// or a time expression ("1d", "1w", "30d", "1m") matching slack-mcp-server.
pub fn parse_limit_or_duration(input: &str, now_secs: u64) -> Result<HistoryLimit> {
    let s = input.trim();
    if s.is_empty() {
        return Err(SlackError::usage("limit cannot be empty", None));
    }
    if let Ok(n) = s.parse::<usize>() {
        if n == 0 {
            return Err(SlackError::usage(
                "limit must be a positive integer",
                Some("Pass a count between 1 and 200, or a duration like 1d, 7d, 1w, 1m.".into()),
            ));
        }
        return Ok(HistoryLimit::Count(n.clamp(1, 200)));
    }
    if let Some((num_part, unit)) = split_unit(s)
        && let Ok(n) = num_part.parse::<i64>()
        && n > 0
    {
        let oldest_secs = match unit {
            "d" => Some(
                (now_secs as i64)
                    .saturating_sub(n.saturating_mul(86_400))
                    .max(0),
            ),
            "w" => Some(
                (now_secs as i64)
                    .saturating_sub(n.saturating_mul(7 * 86_400))
                    .max(0),
            ),
            "m" => {
                let days_now = (now_secs as i64).div_euclid(86_400);
                let (y, m, d) = civil_from_days(days_now);
                let (oy, om, od) = subtract_months(y, m, d, n);
                Some((days_from_civil(oy, om, od) * 86_400).max(0))
            }
            _ => None,
        };
        if let Some(oldest_secs) = oldest_secs {
            return Ok(HistoryLimit::Duration {
                oldest: format!("{oldest_secs}.000000"),
                latest: format!("{now_secs}.000000"),
            });
        }
    }
    Err(SlackError::usage(
        format!("invalid limit '{input}'"),
        Some("Use a positive number (e.g. 50) or a duration ending in d, w, or m (e.g. 1d, 1w, 30d, 1m).".into()),
    ))
}

fn month_number(s: &str) -> Option<u32> {
    match s.to_ascii_lowercase().as_str() {
        "january" | "jan" => Some(1),
        "february" | "feb" => Some(2),
        "march" | "mar" => Some(3),
        "april" | "apr" => Some(4),
        "may" => Some(5),
        "june" | "jun" => Some(6),
        "july" | "jul" => Some(7),
        "august" | "aug" => Some(8),
        "september" | "sep" | "sept" => Some(9),
        "october" | "oct" => Some(10),
        "november" | "nov" => Some(11),
        "december" | "dec" => Some(12),
        _ => None,
    }
}

/// Parse flexible dates (YYYY-MM-DD, YYYY/MM/DD, MM/DD/YYYY, DD-MM-YYYY, "Jan 2, 2006",
/// "2 Jan 2006", "July 2026", "2026 July", "today", "yesterday", "tomorrow", "N days ago")
/// into `(utc_day_epoch_secs, "YYYY-MM-DD")`.
pub fn parse_flexible_date(date_str: &str, now_secs: i64) -> Result<(i64, String)> {
    let trimmed = date_str.trim();
    if trimmed.is_empty() {
        return Err(SlackError::usage("date filter cannot be empty", None));
    }
    let lower = trimmed.to_ascii_lowercase();
    let today_days = now_secs.div_euclid(86_400);

    let make = |y: i64, m: u32, d: u32| -> Option<(i64, String)> {
        if !is_valid_ymd(y, m, d) {
            return None;
        }
        Some((
            days_from_civil(y, m, d) * 86_400,
            format!("{y:04}-{m:02}-{d:02}"),
        ))
    };

    match lower.as_str() {
        "today" => {
            let (y, m, d) = civil_from_days(today_days);
            return Ok(make(y, m, d).unwrap());
        }
        "yesterday" => {
            let (y, m, d) = civil_from_days(today_days - 1);
            return Ok(make(y, m, d).unwrap());
        }
        "tomorrow" => {
            let (y, m, d) = civil_from_days(today_days + 1);
            return Ok(make(y, m, d).unwrap());
        }
        _ => {}
    }

    static DAYS_AGO_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d+)\s+days?\s+ago$").unwrap());
    if let Some(caps) = DAYS_AGO_RE.captures(&lower)
        && let Ok(n) = caps[1].parse::<i64>()
    {
        let (y, m, d) = civil_from_days(today_days - n);
        return Ok(make(y, m, d).unwrap());
    }

    // Numeric date formats: YYYY-MM-DD, YYYY/MM/DD, MM-DD-YYYY, MM/DD/YYYY, DD-MM-YYYY, DD/MM/YYYY
    static NUM_DATE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,4})[-/](\d{1,2})[-/](\d{1,4})$").unwrap());
    if let Some(caps) = NUM_DATE_RE.captures(trimmed) {
        let a: i64 = caps[1].parse().unwrap();
        let b: u32 = caps[2].parse().unwrap();
        let c: i64 = caps[3].parse().unwrap();
        if caps[1].len() == 4 {
            if let Some(res) = make(a, b, c as u32) {
                return Ok(res);
            }
        } else if caps[3].len() == 4 {
            // Try MM-DD-YYYY first, then DD-MM-YYYY (matches slack-mcp-server order)
            if let Some(res) = make(c, a as u32, b) {
                return Ok(res);
            }
            if let Some(res) = make(c, b, a as u32) {
                return Ok(res);
            }
        }
    }

    // Month-Year: "2026 July" or "July 2026"
    static MON_YEAR_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{4})\s+([A-Za-z]+)$|^([A-Za-z]+)\s+(\d{4})$").unwrap());
    if let Some(caps) = MON_YEAR_RE.captures(trimmed) {
        let (year_str, mon_str) = match (caps.get(1), caps.get(2)) {
            (Some(y), Some(m)) => (y.as_str(), m.as_str()),
            _ => (caps.get(4).unwrap().as_str(), caps.get(3).unwrap().as_str()),
        };
        if let (Ok(y), Some(m)) = (year_str.parse::<i64>(), month_number(mon_str))
            && let Some(res) = make(y, m, 1)
        {
            return Ok(res);
        }
    }

    // Day-Month-Year: "2 Jan 2006", "2-Jan-2006"
    static DMY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,2})[-\s]+([A-Za-z]+)[-\s]+(\d{4})$").unwrap());
    if let Some(caps) = DMY_RE.captures(trimmed)
        && let (Ok(d), Some(m), Ok(y)) = (
            caps[1].parse::<u32>(),
            month_number(&caps[2]),
            caps[3].parse::<i64>(),
        )
        && let Some(res) = make(y, m, d)
    {
        return Ok(res);
    }

    // Month-Day-Year: "Jan 2, 2006", "January 2 2006", "Jan-2-2006"
    static MDY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([A-Za-z]+)[-\s]+(\d{1,2}),?[-\s]+(\d{4})$").unwrap());
    if let Some(caps) = MDY_RE.captures(trimmed)
        && let (Some(m), Ok(d), Ok(y)) = (
            month_number(&caps[1]),
            caps[2].parse::<u32>(),
            caps[3].parse::<i64>(),
        )
        && let Some(res) = make(y, m, d)
    {
        return Ok(res);
    }

    // Year-Month-Day: "2006-Jan-2", "2006 Jan 2"
    static YMD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{4})[-\s]+([A-Za-z]+)[-\s]+(\d{1,2})$").unwrap());
    if let Some(caps) = YMD_RE.captures(trimmed)
        && let (Ok(y), Some(m), Ok(d)) = (
            caps[1].parse::<i64>(),
            month_number(&caps[2]),
            caps[3].parse::<u32>(),
        )
        && let Some(res) = make(y, m, d)
    {
        return Ok(res);
    }

    Err(SlackError::usage(
        format!("unable to parse date '{date_str}'"),
        Some("Use YYYY-MM-DD, today, yesterday, '3 days ago', or 'Jan 2, 2026'.".into()),
    ))
}

pub fn build_date_filters(
    before: Option<&str>,
    after: Option<&str>,
    on: Option<&str>,
    during: Option<&str>,
    now_secs: i64,
) -> Result<Vec<(&'static str, String)>> {
    if let Some(on_val) = on {
        if during.is_some() || before.is_some() || after.is_some() {
            return Err(SlackError::usage(
                "'--on' cannot be combined with '--before', '--after', or '--during'",
                None,
            ));
        }
        let (_, normalized) = parse_flexible_date(on_val, now_secs)?;
        return Ok(vec![("on", normalized)]);
    }
    if let Some(during_val) = during {
        if before.is_some() || after.is_some() {
            return Err(SlackError::usage(
                "'--during' cannot be combined with '--before' or '--after'",
                None,
            ));
        }
        let (_, normalized) = parse_flexible_date(during_val, now_secs)?;
        return Ok(vec![("during", normalized)]);
    }

    let mut out = Vec::new();
    let after_parsed = match after {
        Some(v) => Some(parse_flexible_date(v, now_secs)?),
        None => None,
    };
    let before_parsed = match before {
        Some(v) => Some(parse_flexible_date(v, now_secs)?),
        None => None,
    };
    if let (Some((a_ts, _)), Some((b_ts, _))) = (&after_parsed, &before_parsed)
        && a_ts > b_ts
    {
        return Err(SlackError::usage(
            "'--after' date cannot be later than '--before' date",
            None,
        ));
    }
    if let Some((_, norm)) = before_parsed {
        out.push(("before", norm));
    }
    if let Some((_, norm)) = after_parsed {
        out.push(("after", norm));
    }
    Ok(out)
}

/// Parse a Slack permalink URL into (channel_id, message_ts, optional thread_ts).
pub fn parse_permalink(url: &str) -> Option<(String, String, Option<String>)> {
    static PERMALINK_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/archives/([A-Z0-9]+)/p(\d{10})(\d{6})").unwrap());
    let caps = PERMALINK_RE.captures(url)?;
    let channel = caps[1].to_string();
    let ts = format!("{}.{}", &caps[2], &caps[3]);
    let thread_ts = extract_thread_ts_from_url(url);
    Some((channel, ts, thread_ts))
}

pub fn extract_thread_ts_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == "thread_ts")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

fn is_filter_key(key: &str) -> bool {
    matches!(
        key,
        "is" | "in" | "from" | "with" | "before" | "after" | "on" | "during"
    )
}

/// Split raw query into free text + Slack filters, merge extra filters without duplicates,
/// and serialize in canonical order.
pub fn split_and_build_search_query(raw_query: &str, extra_filters: &[(&str, String)]) -> String {
    let mut free_text: Vec<String> = Vec::new();
    let mut filters: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for tok in raw_query.split_whitespace() {
        if let Some((k, v)) = tok.split_once(':') {
            let kl = k.to_ascii_lowercase();
            if is_filter_key(&kl) && !v.is_empty() {
                let entry = filters.entry(kl).or_default();
                if !entry.iter().any(|e| e == v) {
                    entry.push(v.to_string());
                }
                continue;
            }
        }
        free_text.push(tok.to_string());
    }

    for (k, v) in extra_filters {
        let entry = filters.entry((*k).to_string()).or_default();
        if !entry.iter().any(|e| e == v) {
            entry.push(v.clone());
        }
    }

    let mut out = free_text;
    for key in [
        "is", "in", "from", "with", "before", "after", "on", "during",
    ] {
        if let Some(vals) = filters.get(key) {
            for val in vals {
                out.push(format!("{key}:{val}"));
            }
        }
    }
    out.join(" ")
}

/// Evaluate link unfurling policy matching slack-mcp-server's `IsUnfurlingEnabled`:
/// - "", "false", "no", "0" => false
/// - "true", "yes", "1" => true
/// - comma-separated domain allowlist => true only if text contains at least one URL
///   and EVERY URL's host matches an allowed domain (exact or subdomain).
pub fn is_unfurling_enabled(text: &str, opt: &str) -> bool {
    let opt = opt.trim();
    if opt.is_empty()
        || opt.eq_ignore_ascii_case("false")
        || opt.eq_ignore_ascii_case("no")
        || opt == "0"
    {
        return false;
    }
    if opt.eq_ignore_ascii_case("true") || opt.eq_ignore_ascii_case("yes") || opt == "1" {
        return true;
    }
    let allowed: Vec<String> = opt
        .split(',')
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    if allowed.is_empty() {
        return false;
    }

    static URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"https?://[^\s<>|")']+"#).unwrap());
    let mut found_any = false;
    for m in URL_RE.find_iter(text) {
        let Some(host_lc) = Url::parse(m.as_str())
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        else {
            return false;
        };
        found_any = true;
        let permitted = allowed
            .iter()
            .any(|d| host_lc == *d || host_lc.ends_with(&format!(".{d}")));
        if !permitted {
            return false;
        }
    }
    found_any
}

/// Clean Slack mrkdwn syntax for compact agent/human readability while preserving full URLs.
pub fn clean_slack_text<FU, FC>(raw: &str, mut resolve_user: FU, mut resolve_channel: FC) -> String
where
    FU: FnMut(&str) -> String,
    FC: FnMut(&str) -> Option<String>,
{
    static MENTION_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<@([A-Z0-9]+)(?:\|([^>]+))?>").unwrap());
    static CHAN_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<#([A-Z0-9]+)(?:\|([^>]+))?>").unwrap());
    static SPECIAL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<!([^|>]+)(?:\|([^>]+))?>").unwrap());
    static LINK_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<(https?://[^|>]+)(?:\|([^>]+))?>").unwrap());

    let step1 = MENTION_RE.replace_all(raw, |caps: &regex::Captures| {
        if let Some(label) = caps.get(2) {
            format!("@{}", label.as_str())
        } else {
            format!("@{}", resolve_user(&caps[1]))
        }
    });

    let step2 = CHAN_RE.replace_all(&step1, |caps: &regex::Captures| {
        if let Some(name) = caps.get(2) {
            format!("#{}", name.as_str())
        } else if let Some(resolved) = resolve_channel(&caps[1]) {
            format!("#{}", resolved.trim_start_matches('#'))
        } else {
            format!("#{}", &caps[1])
        }
    });

    let step3 = SPECIAL_RE.replace_all(&step2, |caps: &regex::Captures| {
        if let Some(label) = caps.get(2) {
            label.as_str().to_string()
        } else {
            format!("@{}", &caps[1])
        }
    });

    let step4 = LINK_RE.replace_all(&step3, |caps: &regex::Captures| {
        let url = &caps[1];
        match caps.get(2) {
            Some(label) if label.as_str() != url => format!("{} ({url})", label.as_str()),
            _ => url.to_string(),
        }
    });

    step4
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        // Last, so "&amp;lt;" decodes once to "&lt;", not twice to "<".
        .replace("&amp;", "&")
}

/// Extract readable text from Slack Block Kit JSON (`header`, `section`, `rich_text`, `context`).
pub fn extract_blocks_text(blocks: &Value) -> String {
    let Some(arr) = blocks.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in arr {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        match btype {
            "header" => {
                if let Some(t) = block.pointer("/text/text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    parts.push(t.to_string());
                }
            }
            "section" => {
                if let Some(t) = block.pointer("/text/text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    parts.push(t.to_string());
                }
                if let Some(fields) = block.get("fields").and_then(Value::as_array) {
                    for f in fields {
                        if let Some(t) = f.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            parts.push(t.to_string());
                        }
                    }
                }
            }
            "rich_text" => {
                if let Some(elems) = block.get("elements").and_then(Value::as_array) {
                    let rt = extract_rich_text_elements(elems);
                    if !rt.is_empty() {
                        parts.push(rt);
                    }
                }
            }
            "context" => {
                if let Some(elems) = block.get("elements").and_then(Value::as_array) {
                    for elem in elems {
                        if let Some(t) = elem.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            parts.push(t.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    parts.join(" ")
}

fn extract_rich_text_elements(elems: &[Value]) -> String {
    let mut parts = Vec::new();
    for elem in elems {
        let etype = elem.get("type").and_then(Value::as_str).unwrap_or("");
        match etype {
            "rich_text_section" | "rich_text_quote" | "rich_text_preformatted" => {
                if let Some(sub) = elem.get("elements").and_then(Value::as_array) {
                    let s = extract_rich_text_section(sub);
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
            }
            "rich_text_list" => {
                if let Some(sub) = elem.get("elements").and_then(Value::as_array) {
                    let s = extract_rich_text_elements(sub);
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
            }
            _ => {}
        }
    }
    parts.join(" ")
}

fn extract_rich_text_section(elems: &[Value]) -> String {
    let mut out = String::new();
    for elem in elems {
        let etype = elem.get("type").and_then(Value::as_str).unwrap_or("");
        match etype {
            "text" => {
                if let Some(t) = elem.get("text").and_then(Value::as_str) {
                    out.push_str(t);
                }
            }
            "link" => {
                if let Some(t) = elem
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str(t);
                } else if let Some(u) = elem.get("url").and_then(Value::as_str) {
                    out.push_str(u);
                }
            }
            "broadcast" => {
                if let Some(r) = elem.get("range").and_then(Value::as_str) {
                    out.push('@');
                    out.push_str(r);
                }
            }
            "user" => {
                if let Some(uid) = elem.get("user_id").and_then(Value::as_str) {
                    out.push_str(&format!("<@{uid}>"));
                }
            }
            "channel" => {
                if let Some(cid) = elem.get("channel_id").and_then(Value::as_str) {
                    out.push_str(&format!("<#{cid}>"));
                }
            }
            "emoji" => {
                if let Some(name) = elem.get("name").and_then(Value::as_str) {
                    out.push_str(&format!(":{name}:"));
                }
            }
            _ => {}
        }
    }
    out
}

pub fn has_image_blocks(blocks: &Value) -> bool {
    blocks.as_array().is_some_and(|arr| {
        arr.iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("image"))
    })
}

/// Extract structured text from Slack `attachments` array (matching slack-mcp-server).
pub fn extract_attachments_text(attachments: &Value) -> String {
    let Some(arr) = attachments.as_array() else {
        return String::new();
    };
    let mut descriptions = Vec::new();
    for att in arr {
        let mut parts = Vec::new();
        if let Some(title) = att
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(link) = att
                .get("title_link")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                parts.push(format!("Title: [{title}]({link})"));
            } else {
                parts.push(format!("Title: {title}"));
            }
        }
        if let Some(author) = att
            .get("author_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("Author: {author}"));
        }
        if let Some(pretext) = att
            .get("pretext")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("Pretext: {pretext}"));
        }
        if let Some(text) = att
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                att.get("fallback")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
        {
            parts.push(format!("Text: {text}"));
        }
        if let Some(fields) = att.get("fields").and_then(Value::as_array) {
            for f in fields {
                let t = f.get("title").and_then(Value::as_str).unwrap_or("");
                let v = f.get("value").and_then(Value::as_str).unwrap_or("");
                match (t.is_empty(), v.is_empty()) {
                    (false, false) => parts.push(format!("{t}: {v}")),
                    (false, true) => parts.push(t.to_string()),
                    (true, false) => parts.push(v.to_string()),
                    (true, true) => {}
                }
            }
        }
        if let Some(footer) = att
            .get("footer")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(ts_val) = att.get("ts") {
                let ts_str = match ts_val {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                };
                if !ts_str.is_empty() {
                    parts.push(format!("Footer: {footer} @ {}", ts_to_iso(&ts_str)));
                } else {
                    parts.push(format!("Footer: {footer}"));
                }
            } else {
                parts.push(format!("Footer: {footer}"));
            }
        }
        if let Some(blocks) = att.get("blocks") {
            let bt = extract_blocks_text(blocks);
            if !bt.is_empty() {
                parts.push(format!("Blocks: {bt}"));
            }
        }
        if !parts.is_empty() {
            descriptions.push(parts.join("; "));
        }
    }
    descriptions.join("\n")
}

/// Extract email metadata from Slack email file objects (`filetype == "email"` or `mode == "email"`).
pub fn extract_email_files_text(files: &Value) -> String {
    let Some(arr) = files.as_array() else {
        return String::new();
    };
    let format_addr = |entry: &Value| -> Option<String> {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        let addr = entry
            .get("address")
            .and_then(Value::as_str)
            .unwrap_or("")
            .replace('@', " at ");
        match (name.is_empty(), addr.is_empty()) {
            (false, false) => Some(format!("{name} - {addr}")),
            (false, true) => Some(name.to_string()),
            (true, false) => Some(addr),
            (true, true) => None,
        }
    };

    let mut parts = Vec::new();
    for f in arr {
        let is_email = f.get("filetype").and_then(Value::as_str) == Some("email")
            || f.get("mode").and_then(Value::as_str) == Some("email");
        if !is_email {
            continue;
        }
        let mut email_parts = Vec::new();
        if let Some(from0) = f.pointer("/from/0").and_then(format_addr) {
            email_parts.push(format!("From: {from0}"));
        }
        if let Some(cc_arr) = f.get("cc").and_then(Value::as_array) {
            let ccs: Vec<String> = cc_arr.iter().filter_map(format_addr).collect();
            if !ccs.is_empty() {
                email_parts.push(format!("CC: {}", ccs.join("/")));
            }
        }
        if let Some(subj) = f
            .get("subject")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                f.get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
        {
            email_parts.push(format!("Subject: {subj}"));
        }
        if !email_parts.is_empty() {
            parts.push(format!("Email, {}", email_parts.join(", ")));
        }
    }
    parts.join(" ")
}

const SLACK_MAX_BLOCKS: usize = 50;
const SLACK_MAX_SECTION_TEXT_CHARS: usize = 3000;
const SLACK_MAX_HEADER_TEXT_CHARS: usize = 150;

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn split_chunks(s: &str, max_chars: usize) -> Vec<String> {
    if s.chars().count() <= max_chars {
        return vec![s.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for line in s.lines() {
        let line_len = line.chars().count();
        if line_len > max_chars {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            let mut rest = line;
            while !rest.is_empty() {
                let piece = truncate_chars(rest, max_chars);
                chunks.push(piece.to_string());
                rest = &rest[piece.len()..];
            }
            continue;
        }
        let extra = if current.is_empty() { 0 } else { 1 };
        if current_len + extra + line_len > max_chars {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push('\n');
            current_len += 1;
        }
        current.push_str(line);
        current_len += line_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Convert simple markdown text into Slack Block Kit section/header/divider blocks,
/// respecting Slack's section text (3000 chars) and header (150 chars) limits.
/// Fenced code blocks are kept verbatim. Errors instead of dropping content when
/// the message needs more than Slack's 50 blocks.
pub fn markdown_to_blocks(md: &str) -> Result<Value> {
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut fence: Option<Vec<&str>> = None;

    let section =
        |text: String| json!({ "type": "section", "text": { "type": "mrkdwn", "text": text } });
    let flush = |para: &mut Vec<&str>, blocks: &mut Vec<Value>| {
        if !para.is_empty() {
            for chunk in split_chunks(&para.join("\n"), SLACK_MAX_SECTION_TEXT_CHARS) {
                blocks.push(section(chunk));
            }
            para.clear();
        }
    };
    // Each chunk of a long fence is re-wrapped so every section renders as code.
    let flush_fence = |lines: &[&str], blocks: &mut Vec<Value>| {
        let wrap = "```\n\n```".chars().count();
        for chunk in split_chunks(&lines.join("\n"), SLACK_MAX_SECTION_TEXT_CHARS - wrap) {
            blocks.push(section(format!("```\n{chunk}\n```")));
        }
    };

    for line in md.lines() {
        let trimmed = line.trim();
        if let Some(lines) = fence.as_mut() {
            if trimmed.starts_with("```") {
                flush_fence(lines, &mut blocks);
                fence = None;
            } else {
                lines.push(line);
            }
        } else if trimmed.starts_with("```") {
            flush(&mut para, &mut blocks);
            fence = Some(Vec::new());
        } else if trimmed == "---" || trimmed == "***" {
            flush(&mut para, &mut blocks);
            blocks.push(json!({ "type": "divider" }));
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            flush(&mut para, &mut blocks);
            let header = truncate_chars(rest.trim(), SLACK_MAX_HEADER_TEXT_CHARS);
            blocks.push(json!({
                "type": "header",
                "text": { "type": "plain_text", "text": header }
            }));
        } else if trimmed.is_empty() {
            flush(&mut para, &mut blocks);
        } else {
            para.push(line);
        }
    }
    // An unclosed fence still renders as code up to the end of the message.
    if let Some(lines) = fence {
        flush_fence(&lines, &mut blocks);
    }
    flush(&mut para, &mut blocks);
    if blocks.len() > SLACK_MAX_BLOCKS {
        return Err(SlackError::usage(
            format!(
                "message needs {} blocks; Slack allows at most {SLACK_MAX_BLOCKS}",
                blocks.len()
            ),
            Some("Shorten the message, send it in parts, or use --content-type plain.".into()),
        ));
    }
    Ok(Value::Array(blocks))
}

pub fn encode_cursor(prefix: &str, value: usize) -> String {
    BASE64.encode(format!("{prefix}:{value}"))
}

pub fn decode_cursor(cursor: &str, expected_prefix: &str) -> Result<usize> {
    let bytes = BASE64
        .decode(cursor.trim())
        .map_err(|_| SlackError::usage(format!("invalid cursor '{cursor}'"), None))?;
    let s = String::from_utf8(bytes)
        .map_err(|_| SlackError::usage(format!("invalid cursor '{cursor}'"), None))?;
    let (prefix, val) = s
        .split_once(':')
        .ok_or_else(|| SlackError::usage(format!("invalid cursor '{cursor}'"), None))?;
    if prefix != expected_prefix {
        return Err(SlackError::usage(
            format!("invalid cursor '{cursor}'"),
            None,
        ));
    }
    val.parse::<usize>()
        .map_err(|_| SlackError::usage(format!("invalid cursor '{cursor}'"), None))
}

pub fn is_image_mimetype(mimetype: &str) -> bool {
    mimetype.starts_with("image/")
}

pub fn is_text_mimetype(mimetype: &str) -> bool {
    mimetype.starts_with("text/")
        || matches!(
            mimetype,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-yaml"
                | "application/x-sh"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_to_blocks_enforces_slack_block_kit_limits() {
        // Header > 150 chars is truncated cleanly
        let long_header = format!("# {}", "H".repeat(200));
        let blocks = markdown_to_blocks(&long_header).unwrap();
        let arr = blocks.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(
            arr[0]["text"]["text"].as_str().unwrap().chars().count(),
            150
        );

        // Single paragraph > 3000 chars is split into multiple <= 3000-char sections
        let long_para = format!("{}\n{}", "a".repeat(2000), "b".repeat(2000));
        let blocks = markdown_to_blocks(&long_para).unwrap();
        let arr = blocks.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(
            arr.iter()
                .all(|b| b["text"]["text"].as_str().unwrap().chars().count() <= 3000)
        );

        // Single unbroken line > 3000 chars is split on char boundaries
        let huge_line = "x".repeat(6500);
        let blocks = markdown_to_blocks(&huge_line).unwrap();
        let arr = blocks.as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["text"]["text"].as_str().unwrap().len(), 3000);
        assert_eq!(arr[1]["text"]["text"].as_str().unwrap().len(), 3000);
        assert_eq!(arr[2]["text"]["text"].as_str().unwrap().len(), 500);

        // More than 50 blocks is an error, never a silent cut
        let para = |n: usize| {
            (0..n)
                .map(|i| format!("para {i}"))
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        assert_eq!(
            markdown_to_blocks(&para(50))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            50
        );
        assert_eq!(markdown_to_blocks(&para(51)).unwrap_err().code, 2);
    }

    #[test]
    fn parse_limit_duration_uses_rolling_24h_and_7d_windows() {
        let now = 1_700_050_000u64;
        match parse_limit_or_duration("1d", now).unwrap() {
            HistoryLimit::Duration { oldest, latest } => {
                assert_eq!(oldest, format!("{}.000000", now - 86_400));
                assert_eq!(latest, format!("{now}.000000"));
            }
            other => panic!("expected Duration, got {other:?}"),
        }
        match parse_limit_or_duration("1w", now).unwrap() {
            HistoryLimit::Duration { oldest, .. } => {
                assert_eq!(oldest, format!("{}.000000", now - 7 * 86_400));
            }
            other => panic!("expected Duration, got {other:?}"),
        }
    }
}
