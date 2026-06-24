//! User configuration file.
//!
//! Optional JSON at `~/.config/claude-quota/config.json` (or
//! `$XDG_CONFIG_HOME/claude-quota/config.json`). Currently controls caching:
//!
//! ```json
//! {
//!   "cache_enabled": true,
//!   "cache_ttl_secs": 60
//! }
//! ```
//!
//! Precedence is CLI flag > config file > built-in default. Missing file or
//! missing field falls back to defaults; a malformed file warns and uses
//! defaults.

use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize, Default)]
pub struct Config {
    /// Master switch for caching (read + write). Default: true.
    pub cache_enabled: Option<bool>,
    /// Cache freshness window in seconds. Default: 60.
    pub cache_ttl_secs: Option<i64>,
}

fn config_path() -> Option<PathBuf> {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(s) if !s.is_empty() => PathBuf::from(s),
        _ => PathBuf::from(std::env::var("HOME").ok()?).join(".config"),
    };
    Some(base.join("claude-quota/config.json"))
}

impl Config {
    /// Load the config file. Absent file → defaults (silently); malformed file
    /// → defaults with a stderr warning.
    pub fn load() -> Config {
        let Some(path) = config_path() else {
            return Config::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Config::default();
        };
        match serde_json::from_str(&text) {
            Ok(cfg) => cfg,
            Err(e) => {
                eprintln!("⚠ 配置文件解析失败（{}）：{e}，已使用默认值", path.display());
                Config::default()
            }
        }
    }

    pub fn path_string() -> String {
        config_path()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    }
}
