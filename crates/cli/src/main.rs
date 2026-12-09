//! claude-quota — local, read-only macOS CLI to inspect Claude Code account
//! quota / rate-limit usage.
//!
//! Reads the Claude Code OAuth access token from the macOS Keychain and queries
//! the Claude usage endpoint. Never uploads anything, never prints or persists
//! secrets.

use chrono::{DateTime, TimeZone, Utc};
use clap::{Parser, Subcommand};
use claude_quota_core::cache::Cache;
use claude_quota_core::config::Config;
use claude_quota_core::keychain::{self, KeychainError, OauthCreds, ServiceMeta};
use claude_quota_core::profile::{self, AccountProfile};
use claude_quota_core::usage::{self, BreakdownRow, ExtraUsage, UsageError};
use serde_json::{json, Value};
use std::io::IsTerminal;

#[derive(Parser)]
#[command(
    name = "claude-quota",
    version,
    about = "Inspect Claude Code account quota / rate-limit usage (local, read-only)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// List detected Claude Code Keychain services (never shows secrets)
    #[arg(long)]
    list: bool,

    /// Query a specific Keychain service name
    #[arg(long)]
    service: Option<String>,

    /// Output JSON instead of a human table
    #[arg(long)]
    json: bool,

    /// Print diagnostics to stderr (never secrets)
    #[arg(long)]
    debug: bool,

    /// Skip reading the cache this run and force a fresh request
    #[arg(long)]
    no_cache: bool,

    /// Cache TTL in seconds (overrides config; default 60)
    #[arg(long)]
    cache_ttl: Option<i64>,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the config file (show / set / path)
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Show the config file path and current values
    Show,
    /// Print the config file path
    Path,
    /// Set a value. Keys: cache-ttl <secs>, cache-enabled <true|false>
    Set { key: String, value: String },
}

fn main() {
    let cli = Cli::parse();
    let code = match &cli.command {
        Some(Command::Config { action }) => cmd_config(action.as_ref()),
        None if cli.list => cmd_list(&cli),
        None => cmd_query(&cli),
    };
    std::process::exit(code);
}

// ---------------------------------------------------------------------------
// `config` subcommand
// ---------------------------------------------------------------------------

fn cmd_config(action: Option<&ConfigAction>) -> i32 {
    match action {
        Some(ConfigAction::Path) => {
            println!("{}", Config::path_string());
            0
        }
        Some(ConfigAction::Set { key, value }) => cmd_config_set(key, value),
        None | Some(ConfigAction::Show) => {
            let cfg = Config::load();
            println!("config: {}", Config::path_string());
            println!(
                "cache_enabled  = {}{}",
                cfg.cache_enabled.unwrap_or(true),
                if cfg.cache_enabled.is_none() { "  (默认)" } else { "" }
            );
            println!(
                "cache_ttl_secs = {}{}",
                cfg.cache_ttl_secs.unwrap_or(60),
                if cfg.cache_ttl_secs.is_none() { "  (默认)" } else { "" }
            );
            0
        }
    }
}

fn cmd_config_set(key: &str, value: &str) -> i32 {
    let (json_key, json_val): (&str, Value) = match key {
        "cache-ttl" | "cache_ttl" | "cache-ttl-secs" | "cache_ttl_secs" => {
            match value.parse::<i64>() {
                Ok(n) if n >= 0 => ("cache_ttl_secs", json!(n)),
                _ => {
                    eprintln!("无效的 cache-ttl 值：{value}（需为非负整数秒）");
                    return 2;
                }
            }
        }
        "cache-enabled" | "cache_enabled" => match parse_bool(value) {
            Some(b) => ("cache_enabled", json!(b)),
            None => {
                eprintln!("无效的 cache-enabled 值：{value}（需为 true 或 false）");
                return 2;
            }
        },
        other => {
            eprintln!("未知配置项：{other}（可用：cache-ttl, cache-enabled）");
            return 2;
        }
    };

    match Config::set_value(json_key, json_val.clone()) {
        Ok(_) => {
            println!("✓ {json_key} = {json_val}");
            0
        }
        Err(e) => {
            eprintln!("写入配置失败：{e}");
            1
        }
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// `--list`
// ---------------------------------------------------------------------------

fn cmd_list(cli: &Cli) -> i32 {
    let services = match keychain::list_services() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("无法枚举 Keychain：{e}");
            return 1;
        }
    };
    if services.is_empty() {
        eprintln!("未发现任何 Claude Code 凭证。请先用官方 Claude Code 登录（claude login）。");
        return 1;
    }

    // Newest-modified first — this is also the auto-selection order.
    let mut services = services;
    services.sort_by(|a, b| b.modified.cmp(&a.modified));

    struct Row {
        service: String,
        has_oauth: bool,
        has_token: bool,
        sub: Option<String>,
        tier: Option<String>,
        plan_display_name: Option<String>,
        modified: Option<DateTime<Utc>>,
        error: Option<String>,
    }

    // Reuse cached live-profile metadata for the matching service (zero network).
    let cached = Cache::load();

    let mut rows = Vec::new();
    for s in &services {
        match keychain::read_creds(&s.name) {
            Ok(c) => {
                let live = cached.as_ref().filter(|cache| cache.service == s.name);
                let sub = live
                    .and_then(|cache| cache.subscription_type.clone())
                    .or(c.subscription_type.clone());
                let tier = live
                    .and_then(|cache| cache.rate_limit_tier.clone())
                    .or(c.rate_limit_tier.clone());
                let plan_display_name = live.and_then(|cache| cache.plan_display_name.clone());
                rows.push(Row {
                    service: s.name.clone(),
                    has_oauth: true,
                    has_token: c.has_access_token(),
                    sub,
                    tier,
                    plan_display_name,
                    modified: s.modified,
                    error: None,
                });
            }
            Err(e) => rows.push(Row {
                service: s.name.clone(),
                has_oauth: false,
                has_token: false,
                sub: None,
                tier: None,
                plan_display_name: None,
                modified: s.modified,
                error: Some(e.to_string()),
            }),
        }
    }

    if cli.json {
        let arr: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "service": r.service,
                    "hasOauth": r.has_oauth,
                    "hasAccessToken": r.has_token,
                    "subscriptionType": r.sub,
                    "planDisplayName": r.plan_display_name,
                    "rateLimitTier": r.tier,
                    "modified": r.modified.map(|d| d.to_rfc3339()),
                    "error": r.error,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr).unwrap_or_default());
        return 0;
    }

    let name_w = rows.iter().map(|r| r.service.len()).max().unwrap_or(7).max(7);
    let plan_w = rows
        .iter()
        .filter_map(|r| r.sub.as_ref().map(String::len))
        .max()
        .unwrap_or(5)
        .max(5);
    let tier_w = rows
        .iter()
        .filter_map(|r| r.tier.as_ref().map(String::len))
        .max()
        .unwrap_or(4)
        .max(4);

    println!(
        "{:<nw$}  {:<5}  {:<pw$}  {:<tw$}  {}",
        "SERVICE",
        "OAUTH",
        "PLAN",
        "TIER",
        "MODIFIED",
        nw = name_w,
        pw = plan_w,
        tw = tier_w
    );
    for (i, r) in rows.iter().enumerate() {
        let oauth = if r.has_oauth {
            if r.has_token {
                "yes"
            } else {
                "no-tok"
            }
        } else {
            "err"
        };
        let plan = r.sub.as_deref().unwrap_or("-");
        let tier = r.tier.as_deref().unwrap_or("-");
        let modified = r
            .modified
            .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "-".to_string());
        // Mark the auto-selection default (newest modified).
        let marker = if i == 0 { "*" } else { " " };
        println!(
            "{marker}{:<nw$}  {:<5}  {:<pw$}  {:<tw$}  {}",
            r.service,
            oauth,
            plan,
            tier,
            modified,
            nw = name_w,
            pw = plan_w,
            tw = tier_w
        );
        if let Some(err) = &r.error {
            println!("   └─ {err}");
        }
    }
    println!("\n* = 默认自动选择（最近修改）");
    0
}

// ---------------------------------------------------------------------------
// default query
// ---------------------------------------------------------------------------

fn cmd_query(cli: &Cli) -> i32 {
    // Build the ordered candidate list (service name + modified time).
    let candidates: Vec<ServiceMeta> = match &cli.service {
        Some(name) => {
            // Pull modified time from the enumeration if available.
            let modified = keychain::list_services()
                .ok()
                .and_then(|all| all.into_iter().find(|s| &s.name == name))
                .and_then(|s| s.modified);
            vec![ServiceMeta {
                name: name.clone(),
                modified,
            }]
        }
        None => match keychain::list_services() {
            Ok(mut all) => {
                all.sort_by(|a, b| b.modified.cmp(&a.modified));
                all
            }
            Err(e) => {
                eprintln!("无法枚举 Keychain：{e}");
                return 1;
            }
        },
    };

    if candidates.is_empty() {
        eprintln!("未发现任何 Claude Code 凭证。请先用官方 Claude Code 登录（claude login）。");
        return 1;
    }

    let primary = &candidates[0].name;

    // Resolve caching: CLI flag > config file > built-in default.
    // `caching_on` is the master switch (read + write); `--no-cache` only
    // bypasses reading for this run (a fresh result is still written).
    let cfg = Config::load();
    let caching_on = cfg.cache_enabled.unwrap_or(true);
    let read_cache = caching_on && !cli.no_cache;
    let cache_ttl = cli.cache_ttl.or(cfg.cache_ttl_secs).unwrap_or(60);

    if cli.debug {
        eprintln!("[debug] candidates ({}):", candidates.len());
        for c in &candidates {
            eprintln!(
                "[debug]   {} (modified {})",
                c.name,
                c.modified
                    .map(|d| d.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
        }
        eprintln!("[debug] primary target: {primary}");
        eprintln!("[debug] config: {}", Config::path_string());
        eprintln!(
            "[debug] caching_on={caching_on} read_cache={read_cache} cache_ttl={cache_ttl} (--no-cache={})",
            cli.no_cache
        );
    }

    // Cache-first: if the primary target has a fresh cached result, serve it
    // without touching the Keychain or the network.
    if read_cache {
        if let Some(c) = Cache::load() {
            if c.service == *primary && c.is_fresh(cache_ttl) {
                if cli.debug {
                    eprintln!("[debug] serving fresh cache (age {}s)", c.age_secs());
                }
                let cached_profile = AccountProfile {
                    subscription_type: c.subscription_type.clone(),
                    rate_limit_tier: c.rate_limit_tier.clone(),
                    plan_display_name: c.plan_display_name.clone(),
                };
                render(
                    cli,
                    &c.service,
                    &cached_profile,
                    &c.raw,
                    c.fetched_at,
                    CacheState {
                        cached: true,
                        stale: false,
                        age_secs: c.age_secs(),
                    },
                );
                return 0;
            }
        }
    }

    // Try each candidate until one yields usage data.
    let explicit = cli.service.is_some();
    let mut last_problem: Option<String> = None;

    for cand in &candidates {
        let creds = match keychain::read_creds(&cand.name) {
            Ok(c) => c,
            Err(e) => {
                debug_cred_error(cli, &cand.name, &e);
                last_problem = Some(keychain_user_message(&e));
                // A locked keychain affects every item — stop early.
                if matches!(e, KeychainError::Locked(_)) {
                    break;
                }
                continue;
            }
        };

        debug_creds(cli, &cand.name, &creds);

        let token = match creds.access_token() {
            Some(t) => t,
            None => {
                if cli.debug {
                    eprintln!("[debug] {} has no access token — skipping", cand.name);
                }
                last_problem = Some(format!("凭证 {} 缺少 accessToken。", cand.name));
                continue;
            }
        };

        match usage::fetch_usage(token) {
            Ok(raw) => {
                if cli.debug {
                    eprintln!("[debug] usage fetched OK from {}", cand.name);
                }
                let live_profile = match profile::fetch_profile(token) {
                    Ok(p) => {
                        if cli.debug {
                            eprintln!(
                                "[debug] profile fetched OK: planDisplayName={} subscriptionType={} rateLimitTier={}",
                                p.plan_display_name.as_deref().unwrap_or("-"),
                                p.subscription_type.as_deref().unwrap_or("-"),
                                p.rate_limit_tier.as_deref().unwrap_or("-"),
                            );
                        }
                        Some(p)
                    }
                    Err(e) => {
                        if cli.debug {
                            eprintln!("[debug] profile fetch failed (using keychain fallback): {e}");
                        }
                        None
                    }
                };
                let resolved = AccountProfile::merge_with_keychain(
                    live_profile,
                    creds.subscription_type.clone(),
                    creds.rate_limit_tier.clone(),
                );
                let now = Utc::now().timestamp();
                if caching_on {
                    let new_cache = Cache {
                        service: cand.name.clone(),
                        fetched_at: now,
                        subscription_type: resolved.subscription_type.clone(),
                        rate_limit_tier: resolved.rate_limit_tier.clone(),
                        plan_display_name: resolved.plan_display_name.clone(),
                        raw: raw.clone(),
                    };
                    if let Err(e) = new_cache.save() {
                        if cli.debug {
                            eprintln!("[debug] cache save failed: {e}");
                        }
                    }
                }
                render(
                    cli,
                    &cand.name,
                    &resolved,
                    &raw,
                    now,
                    CacheState {
                        cached: false,
                        stale: false,
                        age_secs: 0,
                    },
                );
                return 0;
            }
            Err(UsageError::Unauthorized) => {
                if cli.debug {
                    eprintln!("[debug] 401 from {}", cand.name);
                }
                last_problem = Some(format!(
                    "凭证 {} 已过期或无效（401）。请重新登录 Claude Code（claude login）。",
                    cand.name
                ));
                // In auto mode, another account might still be valid.
                if explicit {
                    break;
                }
                continue;
            }
            Err(e @ UsageError::RateLimited { .. }) | Err(e @ UsageError::Network(_)) => {
                // Transient / not account-specific: show stale cache if we have
                // one for this service, otherwise report the error.
                if cli.debug {
                    eprintln!("[debug] transient error from {}: {e}", cand.name);
                }
                return handle_transient(cli, caching_on, &cand.name, &e);
            }
            Err(e @ UsageError::Http { .. }) => {
                eprintln!("请求 usage 接口失败：{e}");
                return 1;
            }
        }
    }

    eprintln!(
        "未能获取额度信息。{}",
        last_problem.unwrap_or_else(|| "没有可用的凭证。".to_string())
    );
    1
}

/// On 429 / network error, fall back to a stale cache for the same service.
fn handle_transient(cli: &Cli, caching_on: bool, service: &str, err: &UsageError) -> i32 {
    let reason = match err {
        UsageError::RateLimited { retry_after } => match retry_after {
            Some(s) => format!("接口限流（429），请在 {s} 秒后重试。", s = s),
            None => "接口限流（429）。".to_string(),
        },
        UsageError::Network(m) => format!("网络请求失败：{m}", m = m),
        _ => err.to_string(),
    };

    if caching_on {
        if let Some(c) = Cache::load() {
            if c.service == service {
                eprintln!("⚠ {reason} 显示缓存数据。");
                let cached_profile = AccountProfile {
                    subscription_type: c.subscription_type.clone(),
                    rate_limit_tier: c.rate_limit_tier.clone(),
                    plan_display_name: c.plan_display_name.clone(),
                };
                render(
                    cli,
                    &c.service,
                    &cached_profile,
                    &c.raw,
                    c.fetched_at,
                    CacheState {
                        cached: true,
                        stale: true,
                        age_secs: c.age_secs(),
                    },
                );
                return 0;
            }
        }
    }
    eprintln!("{reason}");
    1
}

// ---------------------------------------------------------------------------
// rendering
// ---------------------------------------------------------------------------

struct CacheState {
    cached: bool,
    stale: bool,
    age_secs: i64,
}

fn render(
    cli: &Cli,
    service: &str,
    acct: &AccountProfile,
    raw: &Value,
    fetched_at: i64,
    state: CacheState,
) {
    let now = Utc::now();
    let windows = usage::extract_windows(raw);
    let breakdown = usage::extract_breakdown(raw);
    let extra = usage::extract_extra_usage(raw);
    let plan = profile::plan_display(
        acct.plan_display_name.as_deref(),
        acct.subscription_type.as_deref(),
    );

    if cli.json {
        let win_json: Vec<Value> = windows
            .iter()
            .map(|w| {
                json!({
                    "label": w.label,
                    "key": w.key,
                    "usedPercent": w.used_pct.map(|p| p.round() as i64),
                    "resetsAt": w.resets_at.map(|d| d.to_rfc3339()),
                    "resetsIn": w.resets_at.map(|d| usage::human_until(d, now)),
                    "resetsAtLocal": w.resets_at.map(|d| usage::format_reset_local(d, now)),
                    "weeklyShare": w.weekly_share.as_ref().map(|s| json!({
                        "usedPercentOfWeekly": s.used_pct_of_weekly.round() as i64,
                        "allowancePercentOfWeekly": s.allowance_pct_of_weekly.round() as i64,
                    })),
                })
            })
            .collect();
        let breakdown_json: Vec<Value> = breakdown
            .iter()
            .map(|b| {
                json!({
                    "key": b.key,
                    "displayName": b.display_name,
                    "percent": b.percent.round() as i64,
                    "percentOfLimit": b.percent_of_limit.map(|p| p.round() as i64),
                })
            })
            .collect();
        let extra_json = extra.as_ref().map(|e| {
            json!({
                "enabled": e.enabled,
                "usedAmount": e.used_amount,
                "limitAmount": e.limit_amount,
                "currency": e.currency,
                "usedPercent": e.used_pct.map(|p| p.round() as i64),
            })
        });
        let obj = json!({
            "plan": plan,
            "planDisplayName": acct.plan_display_name,
            "subscriptionType": acct.subscription_type,
            "service": service,
            "rateLimitTier": acct.rate_limit_tier,
            "fetchedAt": Utc.timestamp_opt(fetched_at, 0).single().map(|d| d.to_rfc3339()),
            "cached": state.cached,
            "stale": state.stale,
            "ageSeconds": state.age_secs,
            "windows": win_json,
            "breakdown": breakdown_json,
            "extraUsage": extra_json,
            "raw": raw,
        });
        println!("{}", serde_json::to_string_pretty(&obj).unwrap_or_default());
        return;
    }

    // Color only on an interactive terminal and when NO_COLOR is unset.
    // Bars (plain Unicode) are shown on any terminal; piped output is plain.
    let is_tty = std::io::stdout().is_terminal();
    let color = is_tty && std::env::var_os("NO_COLOR").is_none();

    // Header: "<plan> · <tier>" then service, both compact.
    match acct.rate_limit_tier.as_deref() {
        Some(t) => println!(
            "{} {} {}",
            style(&plan, C_BOLD, color),
            style("·", C_DIM, color),
            style(t, C_DIM, color)
        ),
        None => println!("{}", style(&plan, C_BOLD, color)),
    }
    println!("{}", style(service, C_DIM, color));
    println!();

    if windows.is_empty() {
        println!("（未能从 usage 响应解析出限额窗口，使用 --json 查看原始数据）");
    } else {
        let label_w = windows
            .iter()
            .map(|w| w.label.chars().count())
            .max()
            .unwrap_or(4)
            .max(4)
            + 2;
        for w in &windows {
            print_window(w, label_w, is_tty, color, now);
        }
    }

    if !breakdown.is_empty() || extra.is_some() {
        println!();
        if !breakdown.is_empty() {
            print_breakdown(&breakdown, color);
        }
        if let Some(ex) = &extra {
            print_extra_usage(ex, color);
        }
    }

    if state.stale {
        println!();
        println!(
            "{}",
            style(
                &format!("⚠ 缓存数据（{}秒前），可能已过期", state.age_secs),
                C_YELLOW,
                color
            )
        );
    } else if state.cached {
        println!();
        println!(
            "{}",
            style(&format!("(缓存数据，{}秒前)", state.age_secs), C_DIM, color)
        );
    }
}

// ---------------------------------------------------------------------------
// text styling (hand-rolled ANSI; no extra dependency)
// ---------------------------------------------------------------------------

const C_RESET: &str = "\x1b[0m";
const C_BOLD: &str = "\x1b[1m";
const C_DIM: &str = "\x1b[2m";
const C_GREEN: &str = "\x1b[32m";
const C_YELLOW: &str = "\x1b[33m";
const C_RED: &str = "\x1b[31m";

const BAR_WIDTH: usize = 20;

/// Wrap `s` in an ANSI code when `enabled`, otherwise return it unchanged.
fn style(s: &str, code: &str, enabled: bool) -> String {
    if enabled {
        format!("{code}{s}{C_RESET}")
    } else {
        s.to_string()
    }
}

/// Threshold color: green < 50%, yellow 50–79%, red ≥ 80%.
fn pct_color(p: f64) -> &'static str {
    if p >= 80.0 {
        C_RED
    } else if p >= 50.0 {
        C_YELLOW
    } else {
        C_GREEN
    }
}

/// A fixed-width bar; filled portion in `pcol`, empty portion dimmed.
fn render_bar(pct: f64, color: bool, pcol: &str) -> String {
    let frac = (pct / 100.0).clamp(0.0, 1.0);
    let filled = ((frac * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
    let bar_filled = "█".repeat(filled);
    let bar_empty = "░".repeat(BAR_WIDTH - filled);
    if color {
        format!("{pcol}{bar_filled}{C_DIM}{bar_empty}{C_RESET}")
    } else {
        format!("{bar_filled}{bar_empty}")
    }
}

/// Print one window line. On a TTY: `label  bar  pct  resets  share`. When
/// piped: a plain `label  pct  resets  share` line (no bar, no color).
fn print_window(w: &usage::Window, label_w: usize, is_tty: bool, color: bool, now: DateTime<Utc>) {
    let mut extras = Vec::new();
    if let Some(r) = w.resets_at {
        let rel = usage::human_until(r, now);
        if rel == "now" {
            extras.push("resets now".to_string());
        } else {
            let abs = usage::format_reset_local(r, now);
            extras.push(format!(
                "resets in {rel} {}",
                style(&format!("({abs})"), C_DIM, color)
            ));
        }
    }
    if let Some(s) = &w.weekly_share {
        extras.push(style(
            &format!(
                "{:.0}%/{:.0}% of 7d",
                s.used_pct_of_weekly, s.allowance_pct_of_weekly
            ),
            C_DIM,
            color,
        ));
    }
    let tail = extras.join("   ");
    let label = format!("{:<label_w$}", w.label);

    match w.used_pct {
        Some(p) if is_tty => {
            let pcol = pct_color(p);
            let bar = render_bar(p, color, pcol);
            let pct = style(&format!("{:>3}%", p.round() as i64), pcol, color);
            if tail.is_empty() {
                println!("{label}{bar}  {pct}");
            } else {
                println!("{label}{bar}  {pct}   {tail}");
            }
        }
        Some(p) => {
            let pct = format!("{:>3}%", p.round() as i64);
            if tail.is_empty() {
                println!("{label}{pct}");
            } else {
                println!("{label}{pct}   {tail}");
            }
        }
        None => {
            if tail.is_empty() {
                println!("{label}  —");
            } else {
                println!("{label}  —   {tail}");
            }
        }
    }
}

/// Print 7d surface breakdown using luminance levels:
/// >=50% bold, 1–49% normal, 0% dimmed.
fn print_breakdown(rows: &[BreakdownRow], color: bool) {
    let sep = style(" · ", C_DIM, color);
    let parts: Vec<String> = rows
        .iter()
        .map(|r| {
            let text = format!("{} {:.0}%", r.display_name, r.percent);
            if r.percent >= 50.0 {
                style(&text, C_BOLD, color)
            } else if r.percent > 0.0 {
                text
            } else {
                style(&text, C_DIM, color)
            }
        })
        .collect();
    // "7d 来源" = 7 display columns; +3 spaces aligns with "超额用量" (8 cols + 2 spaces = 10).
    println!("{}   {}", style("7d 来源", C_DIM, color), parts.join(&sep));
}

/// Print extra-usage / spend-beyond-plan status; dimmed when disabled,
/// normal/colored when enabled.
fn print_extra_usage(extra: &ExtraUsage, color: bool) {
    let prefix = style("超额用量", C_DIM, color);
    if !extra.enabled {
        println!("{prefix}  {}", style("未开启", C_DIM, color));
        return;
    }

    let mut summary = match (extra.used_amount, extra.limit_amount) {
        (Some(used), Some(limit)) => format!(
            "{} / {}",
            format_amount(used, extra.currency.as_deref()),
            format_amount(limit, extra.currency.as_deref())
        ),
        (Some(used), None) => format_amount(used, extra.currency.as_deref()),
        (None, Some(limit)) => format!(
            "上限 {}",
            format_amount(limit, extra.currency.as_deref())
        ),
        (None, None) => "已开启".to_string(),
    };
    if let Some(p) = extra.used_pct {
        let pct_text = style(&format!("{:.0}%", p), pct_color(p), color);
        summary.push_str(&format!(" ({pct_text})"));
    }
    println!("{prefix}  {summary}");
}

fn format_amount(amount: f64, currency: Option<&str>) -> String {
    match currency.map(|c| c.to_ascii_uppercase()).as_deref() {
        Some("USD") | None => format!("${amount:.2}"),
        Some("EUR") => format!("€{amount:.2}"),
        Some("GBP") => format!("£{amount:.2}"),
        Some(code) => format!("{code} {amount:.2}"),
    }
}

// ---------------------------------------------------------------------------
// debug helpers (never print secret values)
// ---------------------------------------------------------------------------

fn debug_creds(cli: &Cli, service: &str, creds: &OauthCreds) {
    if !cli.debug {
        return;
    }
    eprintln!("[debug] service: {service}");
    eprintln!("[debug]   has access token: {}", creds.has_access_token());
    eprintln!("[debug]   access token length: {}", creds.access_token_len());
    eprintln!("[debug]   has refresh token: {}", creds.has_refresh_token());
    eprintln!(
        "[debug]   subscriptionType: {}",
        creds.subscription_type.as_deref().unwrap_or("-")
    );
    eprintln!(
        "[debug]   rateLimitTier: {}",
        creds.rate_limit_tier.as_deref().unwrap_or("-")
    );
    match creds.expires_at {
        Some(e) => {
            let secs = if e > 100_000_000_000 { e / 1000 } else { e };
            let human = Utc
                .timestamp_opt(secs, 0)
                .single()
                .map(|d| d.to_rfc3339())
                .unwrap_or_else(|| "invalid".into());
            eprintln!(
                "[debug]   expiresAt: {e} ({human}, expired={})",
                creds.is_expired(Utc::now())
            );
        }
        None => eprintln!("[debug]   expiresAt: -"),
    }
}

fn debug_cred_error(cli: &Cli, service: &str, err: &KeychainError) {
    if cli.debug {
        eprintln!("[debug] read_creds({service}) failed: {err}");
    }
}

/// Translate a keychain error into a user-facing Chinese message.
fn keychain_user_message(err: &KeychainError) -> String {
    match err {
        KeychainError::NotFound(s) => {
            format!("未找到凭证 {s}。请先用官方 Claude Code 登录（claude login）。")
        }
        KeychainError::Locked(s) => format!(
            "Keychain 被锁定或访问被拒绝（{s}）。请解锁登录钥匙串并允许 claude-quota / security 访问后重试。"
        ),
        KeychainError::MissingOauth(s) => format!("凭证 {s} 中没有 claudeAiOauth 数据。"),
        KeychainError::Parse { service, message } => {
            format!("凭证 {service} 的 JSON 解析失败：{message}")
        }
        KeychainError::Command(m) => format!("调用 security 失败：{m}"),
    }
}
