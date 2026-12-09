//! On-disk cache of the last successful usage result.
//!
//! Stored at `~/.cache/claude-quota/cache.json`. Contains ONLY non-secret
//! data: the service name, fetch time, plan/tier, and the raw usage response.
//! Access/refresh tokens are never written here.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
pub struct Cache {
    pub service: String,
    /// Epoch seconds when the usage response was fetched.
    pub fetched_at: i64,
    pub subscription_type: Option<String>,
    pub rate_limit_tier: Option<String>,
    #[serde(default)]
    pub plan_display_name: Option<String>,
    /// Raw usage API response (no secrets).
    pub raw: Value,
}

fn cache_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join(".cache/claude-quota/cache.json"))
}

impl Cache {
    pub fn load() -> Option<Cache> {
        let path = cache_path()?;
        let data = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&data).ok()
    }

    pub fn save(&self) -> std::io::Result<()> {
        if let Some(path) = cache_path() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        }
        Ok(())
    }

    pub fn age_secs(&self) -> i64 {
        Utc::now().timestamp() - self.fetched_at
    }

    pub fn is_fresh(&self, ttl: i64) -> bool {
        let age = self.age_secs();
        age >= 0 && age <= ttl
    }
}
