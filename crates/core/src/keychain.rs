//! macOS Keychain access for Claude Code OAuth credentials.
//!
//! Two operations, both shelling out to `/usr/bin/security`:
//!   - `list_services`: enumerate service names + modification time via
//!     `security dump-keychain` (attributes only — never dumps secrets).
//!   - `read_creds`:     read one item's JSON payload via
//!     `security find-generic-password -s <service> -w`.
//!
//! Token material is held in `OauthCreds`, which deliberately does NOT derive
//! `Debug`, so it can never leak through `{:?}` formatting.

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Deserialize;
use std::process::Command;

/// Base service name Claude Code uses; real items are this exactly or with a
/// `-<hex>` suffix (e.g. `Claude Code-credentials-c75681fc`).
const SERVICE_PREFIX: &str = "Claude Code-credentials";

/// Non-secret metadata about a Keychain generic-password item.
pub struct ServiceMeta {
    pub name: String,
    pub modified: Option<DateTime<Utc>>,
}

/// OAuth credentials parsed from a Keychain item's JSON payload.
///
/// Intentionally not `Debug`/`Serialize` so token material cannot leak. Token
/// fields are private; only non-secret fields and length helpers are exposed.
#[derive(Deserialize)]
pub struct OauthCreds {
    #[serde(rename = "accessToken")]
    access_token: Option<String>,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresAt")]
    pub expires_at: Option<i64>,
    #[serde(rename = "subscriptionType")]
    pub subscription_type: Option<String>,
    #[serde(rename = "rateLimitTier")]
    pub rate_limit_tier: Option<String>,
}

#[derive(Deserialize)]
struct CredFile {
    #[serde(rename = "claudeAiOauth")]
    oauth: Option<OauthCreds>,
}

impl OauthCreds {
    /// The access token, only if present and non-empty.
    pub fn access_token(&self) -> Option<&str> {
        self.access_token.as_deref().filter(|t| !t.is_empty())
    }
    pub fn has_access_token(&self) -> bool {
        self.access_token().is_some()
    }
    /// Length only — never the value. For `--debug`.
    pub fn access_token_len(&self) -> usize {
        self.access_token.as_deref().map(str::len).unwrap_or(0)
    }
    pub fn has_refresh_token(&self) -> bool {
        self.refresh_token
            .as_deref()
            .map(|t| !t.is_empty())
            .unwrap_or(false)
    }
    /// Whether `expires_at` (epoch seconds) is in the past relative to `now`.
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at
            .map(|e| {
                // Heuristic: treat very large values as milliseconds.
                let secs = if e > 100_000_000_000 { e / 1000 } else { e };
                secs < now.timestamp()
            })
            .unwrap_or(false)
    }
}

#[derive(Debug)]
pub enum KeychainError {
    NotFound(String),
    Locked(String),
    MissingOauth(String),
    Parse { service: String, message: String },
    Command(String),
}

impl std::fmt::Display for KeychainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeychainError::NotFound(s) => write!(f, "keychain item not found for service '{s}'"),
            KeychainError::Locked(s) => {
                write!(f, "keychain access denied/locked for service '{s}'")
            }
            KeychainError::MissingOauth(s) => {
                write!(f, "no claudeAiOauth object in payload for service '{s}'")
            }
            KeychainError::Parse { service, message } => {
                write!(f, "failed to parse credential JSON for '{service}': {message}")
            }
            KeychainError::Command(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for KeychainError {}

/// Enumerate Claude Code credential services from the login keychain.
///
/// Uses `dump-keychain`, which prints item *attributes* only (never password
/// data), so this leaks nothing and does not trigger access prompts.
pub fn list_services() -> Result<Vec<ServiceMeta>, KeychainError> {
    let home = std::env::var("HOME")
        .map_err(|_| KeychainError::Command("HOME environment variable not set".into()))?;
    let path = format!("{home}/Library/Keychains/login.keychain-db");

    let out = Command::new("/usr/bin/security")
        .arg("dump-keychain")
        .arg(&path)
        .output()
        .map_err(|e| KeychainError::Command(format!("failed to run /usr/bin/security: {e}")))?;

    // Even on non-zero exit, partial stdout may be usable; parse what we got.
    let text = String::from_utf8_lossy(&out.stdout);

    let mut items = Vec::new();
    let mut cur_mdat: Option<DateTime<Utc>> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("keychain:") {
            // Start of a new item block — reset per-item state.
            cur_mdat = None;
        } else if t.starts_with("\"mdat\"<timedate>=") {
            cur_mdat = parse_mdat(t);
        } else if let Some(name) = parse_svce(t) {
            if name == SERVICE_PREFIX || name.starts_with(&format!("{SERVICE_PREFIX}-")) {
                items.push(ServiceMeta {
                    name: name.to_string(),
                    modified: cur_mdat,
                });
            }
        }
    }
    Ok(items)
}

/// Read and parse the OAuth credentials for a specific service.
pub fn read_creds(service: &str) -> Result<OauthCreds, KeychainError> {
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .output()
        .map_err(|e| KeychainError::Command(format!("failed to run /usr/bin/security: {e}")))?;

    if !out.status.success() {
        let code = out.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&out.stderr);
        // security(1) exit codes: 44 = item not found; 45/51 = interaction not
        // allowed / authorization denied (locked or user declined).
        if code == 44 || stderr.contains("could not be found") {
            return Err(KeychainError::NotFound(service.to_string()));
        }
        if code == 45
            || code == 51
            || stderr.contains("interaction is not allowed")
            || stderr.contains("denied")
        {
            return Err(KeychainError::Locked(service.to_string()));
        }
        return Err(KeychainError::Command(format!(
            "security exited with code {code} for service '{service}'"
        )));
    }

    let payload = String::from_utf8_lossy(&out.stdout);
    let file: CredFile =
        serde_json::from_str(payload.trim()).map_err(|e| KeychainError::Parse {
            service: service.to_string(),
            message: e.to_string(),
        })?;
    file.oauth
        .ok_or_else(|| KeychainError::MissingOauth(service.to_string()))
}

/// Parse a `"svce"<blob>="<value>"` attribute line into its value.
fn parse_svce(line: &str) -> Option<&str> {
    line.strip_prefix("\"svce\"<blob>=\"")?.strip_suffix('"')
}

/// Parse a `"mdat"<timedate>=0x...  "YYYYMMDDHHMMSSZ\000"` line into a UTC time.
fn parse_mdat(line: &str) -> Option<DateTime<Utc>> {
    // Split on quotes; the readable timestamp is the 4th segment.
    let raw = line.split('"').nth(3)?; // e.g. 20260624053250Z\000
    let zpos = raw.find('Z')?;
    let stamp = &raw[..=zpos]; // 20260624053250Z
    let naive = NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%SZ").ok()?;
    Some(naive.and_utc())
}
