//! Background sampler: fetch the usage endpoint on a fixed cadence and stream
//! results to the UI thread, so a slow request or a 429 never freezes input.

use chrono::Utc;
use claude_quota_core::history::{self, Sample, WinSample};
use claude_quota_core::keychain::{self, ServiceMeta};
use claude_quota_core::profile::{self, AccountProfile};
use claude_quota_core::usage::{self, UsageError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// One message from the sampler thread to the UI.
pub enum Msg {
    Ok {
        sample: Sample,
        plan_display_name: Option<String>,
        sub: Option<String>,
        tier: Option<String>,
    },
    Err(String),
}

/// Spawn the sampler. It fetches immediately, then every `interval`, appending
/// each success to the on-disk history and sending it to `tx`. It exits when
/// `stop` is set or the receiver is gone.
pub fn spawn(service: Option<String>, interval: Duration, tx: Sender<Msg>, stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        // Cache live /api/oauth/profile per service so 60s usage ticks don't
        // re-query profile on every sample.
        let mut cached_profile: Option<(String, AccountProfile)> = None;
        loop {
            let msg = match fetch_one(service.as_deref(), &mut cached_profile) {
                Ok((sample, resolved)) => {
                    let _ = history::append(&sample);
                    Msg::Ok {
                        sample,
                        plan_display_name: resolved.plan_display_name,
                        sub: resolved.subscription_type,
                        tier: resolved.rate_limit_tier,
                    }
                }
                Err(e) => Msg::Err(e),
            };
            if tx.send(msg).is_err() {
                return; // UI gone
            }
            // Sleep in small steps so quitting is responsive.
            let mut slept = Duration::ZERO;
            let step = Duration::from_millis(200);
            while slept < interval {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(step);
                slept += step;
            }
        }
    });
}

/// Fetch a single sample, mirroring the CLI's auto-selection (newest service
/// first, skipping expired/invalid creds). Returns a user-facing Chinese error.
fn fetch_one(
    service: Option<&str>,
    cached_profile: &mut Option<(String, AccountProfile)>,
) -> Result<(Sample, AccountProfile), String> {
    let candidates: Vec<ServiceMeta> = match service {
        Some(name) => vec![ServiceMeta {
            name: name.to_string(),
            modified: None,
        }],
        None => {
            let mut all = keychain::list_services().map_err(|e| e.to_string())?;
            all.sort_by_key(|s| std::cmp::Reverse(s.modified));
            all
        }
    };
    if candidates.is_empty() {
        return Err("未发现 Claude Code 凭证（请先 claude login）".into());
    }

    let mut last = "没有可用的凭证".to_string();
    for c in &candidates {
        let creds = match keychain::read_creds(&c.name) {
            Ok(creds) => creds,
            Err(e) => {
                last = e.to_string();
                continue;
            }
        };
        let Some(token) = creds.access_token() else {
            last = format!("凭证 {} 缺少 accessToken", c.name);
            continue;
        };
        match usage::fetch_usage(token) {
            Ok(raw) => {
                let windows = usage::extract_windows(&raw)
                    .into_iter()
                    .filter_map(|w| {
                        w.used_pct.map(|pct| WinSample {
                            key: w.key,
                            label: w.label,
                            pct,
                            reset: w.resets_at.map(|d| d.timestamp()),
                        })
                    })
                    .collect();
                let sample = Sample {
                    t: Utc::now().timestamp(),
                    service: c.name.clone(),
                    windows,
                };
                let live_profile = match cached_profile.as_ref() {
                    Some((svc, prof)) if svc == &c.name => Some(prof.clone()),
                    _ => {
                        let fetched = profile::fetch_profile(token).ok();
                        if let Some(p) = &fetched {
                            *cached_profile = Some((c.name.clone(), p.clone()));
                        }
                        fetched
                    }
                };
                let resolved = AccountProfile::merge_with_keychain(
                    live_profile,
                    creds.subscription_type,
                    creds.rate_limit_tier,
                );
                return Ok((sample, resolved));
            }
            Err(UsageError::Unauthorized) => {
                last = format!("凭证 {} 已过期或无效（401）", c.name);
                continue;
            }
            Err(e) => {
                // Transient / not account-specific — report it, don't burn through
                // every credential.
                return Err(e.to_string());
            }
        }
    }
    Err(last)
}
