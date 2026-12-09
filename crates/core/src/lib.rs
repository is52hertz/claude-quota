//! claude-quota-core — shared engine for the slim CLI and the TUI extension.
//!
//! Holds everything that is independent of the presentation layer: macOS
//! Keychain access, the Claude usage API client, the on-disk cache and config,
//! and the history time-series + gradient math. No TUI dependencies live here,
//! so the slim `claude-quota` binary never links a terminal-UI stack.

pub mod cache;
pub mod config;
pub mod history;
pub mod keychain;
pub mod profile;
pub mod usage;
