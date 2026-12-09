//! Calls the Claude usage endpoint and turns the (undocumented) JSON response
//! into a normalized list of rate-limit windows.
//!
//! The endpoint's exact field names are not contractual, so parsing is
//! tolerant: we recursively look for objects that carry a percentage-like
//! field and (optionally) a reset-time field. Whatever we can't normalize is
//! still available to the caller as the raw `serde_json::Value`.

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Timelike, Utc};
use serde_json::{Map, Value};
use std::collections::HashMap;

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

/// Share of the overall 7d weekly limit allocated to / used by a scoped limit.
#[derive(Clone, Debug, PartialEq)]
pub struct WeeklyShare {
    pub used_pct_of_weekly: f64,
    pub allowance_pct_of_weekly: f64,
}

/// A normalized rate-limit window (e.g. "5h" / "7d" / "Opus" / "Fable").
pub struct Window {
    pub label: String,
    pub key: String,
    pub used_pct: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub weekly_share: Option<WeeklyShare>,
}

/// One product/surface row from `seven_day_breakdown.rows`.
#[derive(Clone, Debug, PartialEq)]
pub struct BreakdownRow {
    pub key: String,
    pub display_name: String,
    pub percent: f64,
    pub percent_of_limit: Option<f64>,
}

/// Normalized extra-usage / spend-beyond-plan state.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtraUsage {
    pub enabled: bool,
    pub used_amount: Option<f64>,
    pub limit_amount: Option<f64>,
    pub currency: Option<String>,
    pub used_pct: Option<f64>,
}

pub enum UsageError {
    Unauthorized,
    RateLimited { retry_after: Option<u64> },
    Network(String),
    Http { status: u16, body: String },
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UsageError::Unauthorized => write!(f, "unauthorized (401)"),
            UsageError::RateLimited { retry_after } => match retry_after {
                Some(s) => write!(f, "rate limited (429), retry after {s}s"),
                None => write!(f, "rate limited (429)"),
            },
            UsageError::Network(m) => write!(f, "network error: {m}"),
            UsageError::Http { status, body } => write!(f, "HTTP {status}: {body}"),
        }
    }
}

/// GET the usage endpoint with the OAuth access token. Returns the raw JSON.
pub fn fetch_usage(access_token: &str) -> Result<Value, UsageError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| UsageError::Network(e.to_string()))?;

    let resp = client
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(
            "User-Agent",
            concat!("claude-quota/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .map_err(|e| UsageError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    if status == 401 {
        return Err(UsageError::Unauthorized);
    }
    if status == 429 {
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        return Err(UsageError::RateLimited { retry_after });
    }
    if !(200..300).contains(&status) {
        let body = resp.text().unwrap_or_default();
        let snippet: String = body.chars().take(300).collect();
        return Err(UsageError::Http {
            status,
            body: snippet,
        });
    }

    resp.json::<Value>()
        .map_err(|e| UsageError::Network(format!("invalid JSON response: {e}")))
}

/// Field names (compared case-insensitively) that mark an object as a window
/// and supply its used-percentage.
const PCT_KEYS: &[&str] = &[
    "utilization",
    "utilisation",
    "percent",
    "percentage",
    "percent_used",
    "used_percent",
    "used_pct",
    "usedpercent",
    "usage_percent",
    "usagepercent",
    "pct",
];

/// Percentage field names on the known top-level windows. These values are
/// already a 0–100 percentage, so they are used as-is (no fraction scaling).
const KNOWN_PCT_KEYS: &[&str] = &["utilization", "percent", "percentage", "used_percent", "used_pct"];

/// Absolute reset-time field names (ISO-8601 string or epoch number).
const ABS_RESET_KEYS: &[&str] = &[
    "resets_at",
    "reset_at",
    "resetsat",
    "reset_time",
    "next_reset",
    "nextreset",
    "resets",
    "reset",
];

/// Relative reset field names (seconds from now).
const REL_RESET_KEYS: &[&str] = &[
    "resets_in",
    "reset_in",
    "resets_in_seconds",
    "reset_in_seconds",
    "seconds_until_reset",
];

/// Keys carrying a different concept (billing / alternate values) that must not
/// be mistaken for a rate-limit window during the last-resort scan.
const NOISE_KEYS: &[&str] = &[
    "limits",
    "spend",
    "extra_usage",
    "seven_day_breakdown",
    "weekly_scoped_shares",
];

/// Extract and order rate-limit windows from a raw usage response.
///
/// Primary path: the `limits[]` array — the account's authoritative, dynamic
/// list of limits. Each entry carries `kind`, `percent`, `resets_at` and, for
/// model-scoped weekly limits, `scope.model.display_name` (e.g. "Sonnet",
/// "Fable"), so the displayed windows adapt to whatever the account actually
/// has. When `weekly_scoped_shares[]` is present, each matching `limit_index`
/// is attached as `weekly_share`.
///
/// Fallback (older / limits-less responses): the top-level `five_hour` /
/// `seven_day` / `seven_day_<model>` keys. Last resort: a tolerant scan.
pub fn extract_windows(raw: &Value) -> Vec<Window> {
    // Primary: limits[]
    if let Some(limits) = raw.get("limits").and_then(Value::as_array) {
        let shares = extract_weekly_shares(raw);
        let out: Vec<Window> = limits
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| window_from_limit(entry, shares.get(&idx).cloned()))
            .collect();
        if !out.is_empty() {
            return finalize(out);
        }
    }

    // Fallback: top-level window keys (`five_hour`, `seven_day`, `seven_day_*`).
    let mut out = Vec::new();
    if let Some(obj) = raw.as_object() {
        if let Some(w) = window_from_value(obj.get("five_hour"), "5h", "five_hour") {
            out.push(w);
        }
        if let Some(w) = window_from_value(obj.get("seven_day"), "7d", "seven_day") {
            out.push(w);
        }
        for (k, v) in obj {
            if k == "seven_day_breakdown" {
                continue;
            }
            if let Some(suffix) = k.strip_prefix("seven_day_") {
                if let Some(w) = window_from_value(Some(v), &scoped_label(suffix), k) {
                    out.push(w);
                }
            }
        }
    }
    if !out.is_empty() {
        return finalize(out);
    }

    // Last resort: tolerant recursive scan.
    walk(raw, "", &mut out);
    finalize(out)
}

/// Extract surface/product breakdown rows from `seven_day_breakdown.rows`.
pub fn extract_breakdown(raw: &Value) -> Vec<BreakdownRow> {
    let Some(rows) = raw
        .get("seven_day_breakdown")
        .and_then(|b| b.get("rows"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let map = row.as_object()?;
            let percent = map.get("percent").and_then(Value::as_f64)?;
            let key = map
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_string);
            let display_name = map
                .get("display_name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| key.clone())?;
            let key = key.unwrap_or_else(|| display_name.clone());
            let percent_of_limit = map.get("percent_of_limit").and_then(Value::as_f64);
            Some(BreakdownRow {
                key,
                display_name,
                percent,
                percent_of_limit,
            })
        })
        .collect()
}

/// Extract extra-usage / spend-beyond-plan state from `spend` and `extra_usage`.
pub fn extract_extra_usage(raw: &Value) -> Option<ExtraUsage> {
    let spend = raw.get("spend").and_then(Value::as_object);
    let extra = raw.get("extra_usage").and_then(Value::as_object);
    if spend.is_none() && extra.is_none() {
        return None;
    }

    let enabled = spend
        .and_then(|s| s.get("enabled").and_then(Value::as_bool))
        .or_else(|| extra.and_then(|e| e.get("is_enabled").and_then(Value::as_bool)))
        .unwrap_or(false);

    let spend_used = spend
        .and_then(|s| s.get("used").or_else(|| s.get("spent")))
        .and_then(parse_money);
    let spend_limit = spend
        .and_then(|s| s.get("limit").or_else(|| s.get("cap")))
        .and_then(parse_money);

    let mut used_amount = spend_used.as_ref().map(|(amt, _)| *amt);
    let mut limit_amount = spend_limit.as_ref().map(|(amt, _)| *amt);
    let mut currency = spend_used
        .and_then(|(_, c)| c)
        .or_else(|| spend_limit.and_then(|(_, c)| c));
    let mut used_pct = spend.and_then(|s| s.get("percent").and_then(Value::as_f64));

    if let Some(e) = extra {
        let decimals = e
            .get("decimal_places")
            .and_then(Value::as_i64)
            .unwrap_or(2) as i32;
        let scale = 10f64.powi(decimals);
        if used_amount.is_none() {
            used_amount = e
                .get("used_credits")
                .and_then(Value::as_f64)
                .map(|v| v / scale);
        }
        if limit_amount.is_none() {
            limit_amount = e
                .get("monthly_limit")
                .and_then(Value::as_f64)
                .map(|v| v / scale);
        }
        if currency.is_none() {
            currency = e
                .get("currency")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if used_pct.is_none() {
            used_pct = e.get("utilization").and_then(Value::as_f64);
        }
    }

    // When disabled with no configured limit, avoid reporting a placeholder 0%.
    if !enabled && limit_amount.is_none() {
        used_pct = None;
    }

    Some(ExtraUsage {
        enabled,
        used_amount,
        limit_amount,
        currency,
        used_pct,
    })
}

fn parse_money(v: &Value) -> Option<(f64, Option<String>)> {
    if let Some(obj) = v.as_object() {
        let minor = obj.get("amount_minor").and_then(Value::as_f64)?;
        let exp = obj.get("exponent").and_then(Value::as_i64).unwrap_or(2) as i32;
        let currency = obj
            .get("currency")
            .and_then(Value::as_str)
            .map(str::to_string);
        return Some((minor / 10f64.powi(exp), currency));
    }
    v.as_f64().map(|n| (n, None))
}

fn extract_weekly_shares(raw: &Value) -> HashMap<usize, WeeklyShare> {
    let mut map = HashMap::new();
    let Some(items) = raw.get("weekly_scoped_shares").and_then(Value::as_array) else {
        return map;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(idx) = obj
            .get("limit_index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
        else {
            continue;
        };
        let Some(used) = obj.get("used_percent_of_weekly").and_then(Value::as_f64) else {
            continue;
        };
        let Some(allowance) = obj
            .get("allowance_percent_of_weekly")
            .and_then(Value::as_f64)
        else {
            continue;
        };
        map.insert(
            idx,
            WeeklyShare {
                used_pct_of_weekly: used,
                allowance_pct_of_weekly: allowance,
            },
        );
    }
    map
}

/// Dedupe by label (keep first) and order 5h, 7d, Opus, then the rest.
fn finalize(mut windows: Vec<Window>) -> Vec<Window> {
    let mut seen = std::collections::HashSet::new();
    windows.retain(|w| seen.insert(w.label.clone()));
    windows.sort_by_key(|w| label_rank(&w.label));
    windows
}

/// Build a window from one `limits[]` entry. Percentage is used as-is (0–100).
fn window_from_limit(entry: &Value, weekly_share: Option<WeeklyShare>) -> Option<Window> {
    let map = entry.as_object()?;
    let pct = num_by_keys(map, &["percent", "utilization", "percentage"])?;
    let kind = map.get("kind").and_then(Value::as_str).unwrap_or("");
    let scope_name = map.get("scope").and_then(|s| {
        s.get("model")
            .and_then(|m| m.get("display_name"))
            .and_then(Value::as_str)
            .or_else(|| {
                s.get("surface").and_then(|sf| {
                    sf.get("display_name")
                        .and_then(Value::as_str)
                        .or_else(|| sf.as_str())
                })
            })
    });
    Some(Window {
        label: limit_label(kind, scope_name),
        key: kind.to_string(),
        used_pct: Some(pct),
        resets_at: find_reset(map),
        weekly_share,
    })
}

/// Friendly label for a `limits[]` entry.
fn limit_label(kind: &str, model: Option<&str>) -> String {
    match kind {
        "session" => "5h".to_string(),
        "weekly_all" => "7d".to_string(),
        _ => match model {
            Some(m) => m.to_string(), // e.g. "Sonnet", "Opus"
            None if kind == "weekly_opus" => "Opus".to_string(),
            None if kind.starts_with("weekly") => "7d".to_string(),
            None if kind.is_empty() => "usage".to_string(),
            None => kind.to_string(),
        },
    }
}

/// Title-case a `seven_day_<suffix>` scope name for the fallback path.
fn scoped_label(suffix: &str) -> String {
    match suffix {
        "opus" => "Opus".to_string(),
        "sonnet" => "Sonnet".to_string(),
        "haiku" => "Haiku".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(f) => f.to_uppercase().collect::<String>() + chars.as_str(),
                None => other.to_string(),
            }
        }
    }
}

/// Build a window from a top-level value (fallback path). Percentage used as-is.
fn window_from_value(val: Option<&Value>, label: &str, key: &str) -> Option<Window> {
    let map = val?.as_object()?;
    let pct = num_by_keys(map, KNOWN_PCT_KEYS)?;
    Some(Window {
        label: label.to_string(),
        key: key.to_string(),
        used_pct: Some(pct),
        resets_at: find_reset(map),
        weekly_share: None,
    })
}

fn walk(v: &Value, key: &str, out: &mut Vec<Window>) {
    match v {
        Value::Object(map) => {
            if let Some(pct) = find_pct(map) {
                out.push(Window {
                    label: friendly_label(key),
                    key: key.to_string(),
                    used_pct: Some(pct),
                    resets_at: find_reset(map),
                    weekly_share: None,
                });
                return; // recognized window — don't descend further
            }
            for (k, child) in map {
                if NOISE_KEYS.contains(&k.as_str()) {
                    continue;
                }
                walk(child, k, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk(item, key, out);
            }
        }
        _ => {}
    }
}

/// Case-insensitive lookup of the first numeric value among `names`,
/// honoring the order of `names` (priority).
fn num_by_keys(map: &Map<String, Value>, names: &[&str]) -> Option<f64> {
    for name in names {
        for (k, v) in map {
            if k.to_lowercase() == *name {
                if let Some(n) = v.as_f64() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn find_pct(map: &Map<String, Value>) -> Option<f64> {
    let n = num_by_keys(map, PCT_KEYS)?;
    // Fractions (0..=1) are scaled to a percentage; values already in 0..100
    // pass through unchanged.
    Some(if n <= 1.0 { n * 100.0 } else { n })
}

fn find_reset(map: &Map<String, Value>) -> Option<DateTime<Utc>> {
    for name in ABS_RESET_KEYS {
        for (k, v) in map {
            if k.to_lowercase() == *name {
                if let Some(dt) = parse_time(v) {
                    return Some(dt);
                }
            }
        }
    }
    for name in REL_RESET_KEYS {
        for (k, v) in map {
            if k.to_lowercase() == *name {
                if let Some(secs) = v.as_f64() {
                    return Some(Utc::now() + Duration::seconds(secs as i64));
                }
            }
        }
    }
    None
}

fn parse_time(v: &Value) -> Option<DateTime<Utc>> {
    match v {
        Value::String(s) => {
            if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                return Some(dt.with_timezone(&Utc));
            }
            s.parse::<i64>().ok().and_then(epoch_to_utc)
        }
        Value::Number(n) => n.as_i64().and_then(epoch_to_utc),
        _ => None,
    }
}

fn epoch_to_utc(n: i64) -> Option<DateTime<Utc>> {
    // Treat very large values as milliseconds.
    let secs = if n > 100_000_000_000 { n / 1000 } else { n };
    Utc.timestamp_opt(secs, 0).single()
}

/// Map a raw response key to a friendly display label.
fn friendly_label(key: &str) -> String {
    let k = key.to_lowercase();
    if k.contains("opus") {
        "Opus".to_string()
    } else if k.contains("five") || k.contains("5h") || k.contains("5_hour") || k.contains("hour") {
        "5h".to_string()
    } else if k.contains("seven") || k.contains("7d") || k.contains("7_day") || k.contains("week") {
        "7d".to_string()
    } else if k.contains("day") {
        "7d".to_string()
    } else if key.is_empty() {
        "usage".to_string()
    } else {
        key.to_string()
    }
}

fn label_rank(label: &str) -> u8 {
    match label {
        "5h" => 0,
        "7d" => 1,
        "Opus" => 2,
        _ => 3,
    }
}

/// Human-friendly compound "time until" string, e.g. `"1d 17h"`, `"4h 35m"`,
/// `"12m"`, or `"now"`.
pub fn human_until(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (target - now).num_seconds();
    if secs <= 0 {
        return "now".to_string();
    }
    let total_mins = secs / 60;
    let days = total_mins / (24 * 60);
    let hours = (total_mins % (24 * 60)) / 60;
    let mins = total_mins % 60;

    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else if mins > 0 {
            format!("{days}d {mins}m")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{}m", mins.max(1))
    }
}

/// Format an absolute reset timestamp in the local timezone:
/// - Same local day: `"HH:MM"` (e.g. `"23:45"`)
/// - Same year: `"MM-DD HH:MM"` (e.g. `"12-11 17:00"`)
/// - Different year: `"YYYY-MM-DD HH:MM"` (e.g. `"2027-01-02 17:00"`)
pub fn format_reset_local(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    format_reset_at(target.with_timezone(&Local), now.with_timezone(&Local))
}

/// Timezone-parameterized formatter for deterministic testing.
pub fn format_reset_at<Tz: TimeZone>(target: DateTime<Tz>, now: DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let rounded = round_to_nearest_minute(target);
    if rounded.date_naive() == now.date_naive() {
        rounded.format("%H:%M").to_string()
    } else if rounded.year() == now.year() {
        rounded.format("%m-%d %H:%M").to_string()
    } else {
        rounded.format("%Y-%m-%d %H:%M").to_string()
    }
}

fn round_to_nearest_minute<Tz: TimeZone>(dt: DateTime<Tz>) -> DateTime<Tz> {
    let extra = if dt.second() >= 30 {
        Duration::seconds((60 - dt.second()) as i64)
    } else {
        Duration::zero()
    };
    let adjusted = dt + extra;
    adjusted
        .with_second(0)
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(adjusted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    #[test]
    fn human_until_formats_compound_durations() {
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 15, 0, 0).unwrap();
        assert_eq!(human_until(now, now), "now");
        assert_eq!(human_until(now - Duration::seconds(10), now), "now");
        assert_eq!(human_until(now + Duration::seconds(30), now), "1m");
        assert_eq!(human_until(now + Duration::minutes(12), now), "12m");
        assert_eq!(human_until(now + Duration::hours(4), now), "4h");
        assert_eq!(
            human_until(now + Duration::hours(4) + Duration::minutes(35), now),
            "4h 35m"
        );
        assert_eq!(human_until(now + Duration::hours(24), now), "1d");
        assert_eq!(
            human_until(now + Duration::hours(24) + Duration::minutes(30), now),
            "1d 30m"
        );
        assert_eq!(
            human_until(now + Duration::hours(41) + Duration::minutes(58), now),
            "1d 17h"
        );
        assert_eq!(human_until(now + Duration::hours(48), now), "2d");
    }

    #[test]
    fn format_reset_at_handles_same_day_cross_day_and_rounding() {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let now = tz.with_ymd_and_hms(2026, 12, 9, 23, 1, 0).unwrap();

        let same_day = tz.with_ymd_and_hms(2026, 12, 9, 23, 45, 10).unwrap();
        assert_eq!(format_reset_at(same_day, now), "23:45");

        let cross_day = tz.with_ymd_and_hms(2026, 12, 11, 16, 59, 59).unwrap();
        assert_eq!(format_reset_at(cross_day, now), "12-11 17:00");

        let cross_year = tz.with_ymd_and_hms(2027, 1, 2, 9, 0, 0).unwrap();
        assert_eq!(format_reset_at(cross_year, now), "2027-01-02 09:00");
    }

    #[test]
    fn extracts_limits_shares_breakdown_and_extra_usage() {
        let raw = json!({
            "limits": [
                {
                    "kind": "session",
                    "percent": 0,
                    "resets_at": null,
                    "scope": null
                },
                {
                    "kind": "weekly_all",
                    "percent": 100,
                    "resets_at": "2026-12-11T09:00:00.466762+00:00",
                    "scope": null
                },
                {
                    "kind": "weekly_scoped",
                    "percent": 65,
                    "resets_at": "2026-12-11T09:00:00.466982+00:00",
                    "scope": {
                        "model": { "display_name": "Fable", "id": null },
                        "surface": null
                    }
                }
            ],
            "weekly_scoped_shares": [
                {
                    "allowance_percent_of_weekly": 50,
                    "limit_index": 2,
                    "used_percent_of_weekly": 33
                }
            ],
            "seven_day_breakdown": {
                "rows": [
                    { "key": "claude_code", "display_name": "Claude Code", "percent": 100, "percent_of_limit": 100 },
                    { "key": "chat", "display_name": "Chats", "percent": 0, "percent_of_limit": 0 }
                ]
            },
            "spend": {
                "enabled": false,
                "limit": null,
                "percent": 0,
                "used": { "amount_minor": 0, "currency": "USD", "exponent": 2 }
            }
        });

        let windows = extract_windows(&raw);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[2].label, "Fable");
        assert_eq!(
            windows[2].weekly_share,
            Some(WeeklyShare {
                used_pct_of_weekly: 33.0,
                allowance_pct_of_weekly: 50.0,
            })
        );

        let breakdown = extract_breakdown(&raw);
        assert_eq!(breakdown.len(), 2);
        assert_eq!(breakdown[0].display_name, "Claude Code");
        assert_eq!(breakdown[0].percent, 100.0);

        let extra = extract_extra_usage(&raw).unwrap();
        assert!(!extra.enabled);
        assert_eq!(extra.used_pct, None);
    }

    #[test]
    fn extracts_enabled_spend_and_surface_scoped_limit() {
        let raw = json!({
            "limits": [
                {
                    "kind": "weekly_scoped",
                    "percent": 40,
                    "scope": {
                        "model": null,
                        "surface": { "display_name": "Cowork" }
                    }
                }
            ],
            "spend": {
                "enabled": true,
                "percent": 25,
                "used": { "amount_minor": 1250, "currency": "USD", "exponent": 2 },
                "limit": { "amount_minor": 5000, "currency": "USD", "exponent": 2 }
            }
        });

        let windows = extract_windows(&raw);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Cowork");

        let extra = extract_extra_usage(&raw).unwrap();
        assert!(extra.enabled);
        assert_eq!(extra.used_amount, Some(12.5));
        assert_eq!(extra.limit_amount, Some(50.0));
        assert_eq!(extra.currency.as_deref(), Some("USD"));
        assert_eq!(extra.used_pct, Some(25.0));
    }

    #[test]
    fn fallback_skips_seven_day_breakdown() {
        let raw = json!({
            "five_hour": { "utilization": 10.0 },
            "seven_day": { "utilization": 20.0 },
            "seven_day_breakdown": { "percent": 100.0, "rows": [] }
        });
        let windows = extract_windows(&raw);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[1].label, "7d");
    }
}
