//! Live account/plan profile lookup via Claude's OAuth profile endpoint.
//!
//! Keychain items store a static sign-in snapshot (`subscriptionType` /
//! `rateLimitTier`) that may go stale after a plan upgrade (e.g. Pro -> Ultra).
//! Calling `GET /api/oauth/profile` with the same OAuth access token returns
//! the server's authoritative plan display name and rate-limit tier.
//!
//! Only non-secret, non-PII plan/tier metadata is extracted; emails, user/org
//! names, UUIDs, and tokens are ignored and never retained or logged.

use serde_json::Value;

const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";

/// Non-secret, non-PII plan metadata resolved for an account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountProfile {
    /// Normalized subscription type (e.g. `"ultra"`, `"max"`, `"pro"`).
    pub subscription_type: Option<String>,
    /// Authoritative rate-limit tier (e.g. `"default_claude_max_20x"`).
    pub rate_limit_tier: Option<String>,
    /// Official plan display name from server (e.g. `"Ultra"`, `"Max"`, `"Pro"`).
    pub plan_display_name: Option<String>,
}

impl AccountProfile {
    /// Overlay live profile fields on top of Keychain fallback metadata.
    pub fn merge_with_keychain(
        profile: Option<AccountProfile>,
        keychain_sub: Option<String>,
        keychain_tier: Option<String>,
    ) -> AccountProfile {
        match profile {
            Some(p) => AccountProfile {
                subscription_type: p.subscription_type.or(keychain_sub),
                rate_limit_tier: p.rate_limit_tier.or(keychain_tier),
                plan_display_name: p.plan_display_name,
            },
            None => AccountProfile {
                subscription_type: keychain_sub,
                rate_limit_tier: keychain_tier,
                plan_display_name: None,
            },
        }
    }
}

/// Best-effort fetch of `/api/oauth/profile` using the OAuth access token.
///
/// Errors contain only transport/status diagnostics (never tokens or response
/// bodies) so callers can safely log them in `--debug` and fall back to
/// Keychain metadata.
pub fn fetch_profile(access_token: &str) -> Result<AccountProfile, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("network error: {e}"))?;

    let resp = client
        .get(PROFILE_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(
            "User-Agent",
            concat!("claude-quota/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .map_err(|e| format!("network error: {e}"))?;

    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }

    let raw = resp
        .json::<Value>()
        .map_err(|e| format!("invalid JSON response: {e}"))?;
    Ok(parse_profile(&raw))
}

/// Extract non-PII plan metadata from a raw `/api/oauth/profile` JSON response.
pub fn parse_profile(raw: &Value) -> AccountProfile {
    let org = raw.get("organization").and_then(Value::as_object);
    let acct = raw.get("account").and_then(Value::as_object);

    let plan_display_name = org
        .and_then(|o| non_empty_str(o.get("plan_display_name")))
        .map(str::to_string)
        .or_else(|| {
            org.and_then(|o| non_empty_str(o.get("plan_display_label")))
                .map(strip_plan_suffix)
                .filter(|s| !s.is_empty())
        });

    let rate_limit_tier = org
        .and_then(|o| non_empty_str(o.get("rate_limit_tier")))
        .map(str::to_string);

    let subscription_type = derive_subscription_type(
        plan_display_name.as_deref(),
        org.and_then(|o| non_empty_str(o.get("organization_type"))),
        acct.and_then(|a| a.get("has_claude_max").and_then(Value::as_bool)),
        acct.and_then(|a| a.get("has_claude_pro").and_then(Value::as_bool)),
    );

    AccountProfile {
        subscription_type,
        rate_limit_tier,
        plan_display_name,
    }
}

/// Human-friendly plan headline (e.g. `"Claude Ultra"`, `"Claude Pro"`).
///
/// Prefers the server's `plan_display_name` when available so rebranded or new
/// plans (like Ultra, whose `organization_type` is still `claude_max`) display
/// accurately without hardcoding every tier.
pub fn plan_display(plan_display_name: Option<&str>, sub: Option<&str>) -> String {
    if let Some(name) = plan_display_name.map(str::trim).filter(|s| !s.is_empty()) {
        if name.to_ascii_lowercase().starts_with("claude") {
            return name.to_string();
        }
        return format!("Claude {name}");
    }

    match sub.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("ultra") => "Claude Ultra".to_string(),
        Some("max") => "Claude Max".to_string(),
        Some("pro") => "Claude Pro".to_string(),
        Some("team") => "Claude Team".to_string(),
        Some("enterprise") => "Claude Enterprise".to_string(),
        Some("free") => "Claude Free".to_string(),
        Some(other) if !other.is_empty() => format!("Claude ({other})"),
        _ => "Claude".to_string(),
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn strip_plan_suffix(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.len() > 5 && trimmed[trimmed.len() - 5..].eq_ignore_ascii_case(" plan") {
        trimmed[..trimmed.len() - 5].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn derive_subscription_type(
    plan_display_name: Option<&str>,
    org_type: Option<&str>,
    has_max: Option<bool>,
    has_pro: Option<bool>,
) -> Option<String> {
    if let Some(name) = plan_display_name {
        if name.eq_ignore_ascii_case("ultra") || name.eq_ignore_ascii_case("claude ultra") {
            return Some("ultra".to_string());
        }
    }

    if let Some(ot) = org_type {
        let low = ot.to_ascii_lowercase();
        let mapped = match low.as_str() {
            "claude_ultra" | "ultra" => "ultra",
            "claude_max" | "max" => "max",
            "claude_pro" | "pro" => "pro",
            "claude_team" | "team" => "team",
            "claude_enterprise" | "enterprise" => "enterprise",
            "claude_free" | "free" => "free",
            other => other.strip_prefix("claude_").unwrap_or(other),
        };
        if !mapped.is_empty() {
            return Some(mapped.to_string());
        }
    }

    if has_max == Some(true) {
        return Some("max".to_string());
    }
    if has_pro == Some(true) {
        return Some("pro".to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ultra_profile_over_claude_max_org_type() {
        let raw = json!({
            "account": {
                "has_claude_max": true,
                "has_claude_pro": false
            },
            "organization": {
                "organization_type": "claude_max",
                "plan_display_label": "Ultra plan",
                "plan_display_name": "Ultra",
                "rate_limit_tier": "default_claude_max_20x"
            }
        });
        let p = parse_profile(&raw);
        assert_eq!(p.plan_display_name.as_deref(), Some("Ultra"));
        assert_eq!(p.subscription_type.as_deref(), Some("ultra"));
        assert_eq!(p.rate_limit_tier.as_deref(), Some("default_claude_max_20x"));
        assert_eq!(
            plan_display(
                p.plan_display_name.as_deref(),
                p.subscription_type.as_deref()
            ),
            "Claude Ultra"
        );
    }

    #[test]
    fn falls_back_to_plan_display_label_when_name_missing() {
        let raw = json!({
            "organization": {
                "organization_type": "claude_pro",
                "plan_display_label": "Pro plan",
                "rate_limit_tier": "default_claude_ai"
            }
        });
        let p = parse_profile(&raw);
        assert_eq!(p.plan_display_name.as_deref(), Some("Pro"));
        assert_eq!(p.subscription_type.as_deref(), Some("pro"));
        assert_eq!(
            plan_display(
                p.plan_display_name.as_deref(),
                p.subscription_type.as_deref()
            ),
            "Claude Pro"
        );
    }

    #[test]
    fn plan_display_avoids_duplicate_claude_prefix() {
        assert_eq!(
            plan_display(Some("Claude Ultra"), Some("max")),
            "Claude Ultra"
        );
        assert_eq!(plan_display(Some("Ultra"), Some("pro")), "Claude Ultra");
        assert_eq!(plan_display(None, Some("ultra")), "Claude Ultra");
        assert_eq!(plan_display(None, Some("max")), "Claude Max");
        assert_eq!(plan_display(None, Some("pro")), "Claude Pro");
        assert_eq!(plan_display(None, None), "Claude");
    }

    #[test]
    fn merge_overlays_live_profile_and_falls_back_to_keychain() {
        let live = AccountProfile {
            subscription_type: Some("ultra".into()),
            rate_limit_tier: Some("default_claude_max_20x".into()),
            plan_display_name: Some("Ultra".into()),
        };
        let merged = AccountProfile::merge_with_keychain(
            Some(live),
            Some("pro".into()),
            Some("default_claude_ai".into()),
        );
        assert_eq!(merged.subscription_type.as_deref(), Some("ultra"));
        assert_eq!(
            merged.rate_limit_tier.as_deref(),
            Some("default_claude_max_20x")
        );
        assert_eq!(merged.plan_display_name.as_deref(), Some("Ultra"));

        let fallback = AccountProfile::merge_with_keychain(
            None,
            Some("pro".into()),
            Some("default_claude_ai".into()),
        );
        assert_eq!(fallback.subscription_type.as_deref(), Some("pro"));
        assert_eq!(
            fallback.rate_limit_tier.as_deref(),
            Some("default_claude_ai")
        );
        assert_eq!(fallback.plan_display_name, None);
    }
}
