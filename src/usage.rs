//! Calls the Claude usage endpoint and turns the (undocumented) JSON response
//! into a normalized list of rate-limit windows.
//!
//! The endpoint's exact field names are not contractual, so parsing is
//! tolerant: we recursively look for objects that carry a percentage-like
//! field and (optionally) a reset-time field. Whatever we can't normalize is
//! still available to the caller as the raw `serde_json::Value`.

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Map, Value};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

/// A normalized rate-limit window (e.g. "5h" / "7d" / "Opus").
pub struct Window {
    pub label: String,
    pub key: String,
    pub used_pct: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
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

/// Top-level usage keys that map directly to the windows we display.
const KNOWN_WINDOWS: &[(&str, &str)] = &[
    ("five_hour", "5h"),
    ("seven_day", "7d"),
    ("seven_day_opus", "Opus"),
];

/// Keys carrying a different concept (alternate views / billing) that must not
/// be mistaken for a rate-limit window during the fallback scan.
const NOISE_KEYS: &[&str] = &["limits", "spend", "extra_usage"];

/// Extract and order rate-limit windows from a raw usage response.
///
/// Primary path: read the known top-level windows (`five_hour`, `seven_day`,
/// `seven_day_opus`). A window is emitted only when its percentage is a real
/// number, so an absent limit (a `null` value) is skipped.
///
/// Fallback (only if none of the known keys are present, e.g. the response
/// shape changed): a tolerant recursive scan that skips known noise keys.
pub fn extract_windows(raw: &Value) -> Vec<Window> {
    let mut out = Vec::new();
    if let Some(obj) = raw.as_object() {
        for (key, label) in KNOWN_WINDOWS {
            if let Some(w) = window_from_value(obj.get(*key), label, key) {
                out.push(w);
            }
        }
    }
    if !out.is_empty() {
        return out;
    }

    walk(raw, "", &mut out);
    let mut seen = std::collections::HashSet::new();
    out.retain(|w| seen.insert(w.label.clone()));
    out.sort_by_key(|w| label_rank(&w.label));
    out
}

/// Build a window from a known top-level value. The percentage is used as-is
/// (these fields are already on a 0–100 scale).
fn window_from_value(val: Option<&Value>, label: &str, key: &str) -> Option<Window> {
    let map = val?.as_object()?;
    let pct = num_by_keys(map, KNOWN_PCT_KEYS)?;
    Some(Window {
        label: label.to_string(),
        key: key.to_string(),
        used_pct: Some(pct),
        resets_at: find_reset(map),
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

/// Human-friendly "time until" string, e.g. "3h" / "1d" / "12m".
pub fn human_until(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let d = target - now;
    let secs = d.num_seconds();
    if secs <= 0 {
        return "now".to_string();
    }
    if d.num_hours() >= 24 {
        format!("{}d", d.num_days().max(1))
    } else if d.num_minutes() >= 60 {
        format!("{}h", d.num_hours())
    } else {
        format!("{}m", d.num_minutes().max(1))
    }
}
