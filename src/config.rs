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
use serde_json::{Map, Value};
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

    /// Set one key in the config file, preserving any other keys already there.
    /// Returns the file path on success. Refuses to clobber an existing file
    /// that is present but not valid JSON.
    pub fn set_value(key: &str, value: Value) -> std::io::Result<PathBuf> {
        let path = config_path()
            .ok_or_else(|| std::io::Error::other("cannot determine config path (HOME unset)"))?;

        let mut obj: Map<String, Value> = match std::fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => Map::new(),
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                std::io::Error::other(format!(
                    "existing config at {} is not valid JSON ({e}); fix or remove it first",
                    path.display()
                ))
            })?,
            Err(_) => Map::new(),
        };

        obj.insert(key.to_string(), value);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let data = serde_json::to_string_pretty(&Value::Object(obj)).map_err(std::io::Error::other)?;
        std::fs::write(&path, data)?;
        Ok(path)
    }
}
