//! claude-quota-tui — full-screen btop-style history / consumption-gradient
//! panel for claude-quota (extension binary).
//!
//! Live-samples the Claude usage endpoint (default once a minute), persists a
//! non-secret history to `~/.cache/claude-quota/history.jsonl`, and renders, per
//! rate-limit window, a braille graph of the used percentage plus a thinner
//! consumption-rate graph. Read-only; never prints or persists secrets.

mod app;
mod braille;
mod sample;

use clap::Parser;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "claude-quota-tui",
    version,
    about = "Full-screen btop-style quota history / consumption-gradient panel"
)]
struct Cli {
    /// Seconds between usage samples (minimum 5)
    #[arg(long, default_value_t = 60)]
    interval: u64,

    /// Minutes of history to display
    #[arg(long, default_value_t = 60)]
    since: u64,

    /// Query a specific Keychain service (default: newest detected)
    #[arg(long)]
    service: Option<String>,
}

fn main() {
    let cli = Cli::parse();
    let mut terminal = ratatui::init();
    let result = app::run(
        &mut terminal,
        Duration::from_secs(cli.interval.max(5)),
        cli.since.max(1),
        cli.service,
    );
    ratatui::restore();
    if let Err(e) = result {
        eprintln!("claude-quota-tui error: {e}");
        std::process::exit(1);
    }
}
