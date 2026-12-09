//! Usage history time-series and consumption-gradient math.
//!
//! The TUI extension samples the usage endpoint roughly once a minute and
//! appends one [`Sample`] per tick to `~/.cache/claude-quota/history.jsonl`
//! (JSON Lines, one object per line, non-secret data only). This module owns
//! both the on-disk format and the pure math that turns a window's samples into
//! a consumption rate (`%/min`) — the "gradient" the TUI plots.
//!
//! All the math is dependency-free and unit-tested; the TUI only formats and
//! draws what these functions return.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;

/// One rate-limit window's reading at a single point in time.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WinSample {
    /// Stable window identifier (e.g. `session`, `weekly_all`, model name).
    pub key: String,
    /// Friendly label as shown to the user (e.g. `5h`, `7d`, `Opus`).
    pub label: String,
    /// Used percentage, 0–100.
    pub pct: f64,
    /// Window reset time as epoch seconds, if known.
    pub reset: Option<i64>,
}

/// One sampling tick: every window's reading at time `t`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Sample {
    /// Epoch seconds when the sample was taken.
    pub t: i64,
    /// Keychain service the reading came from.
    pub service: String,
    pub windows: Vec<WinSample>,
}

/// A single window's reading extracted from the history for the math below.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub t: i64,
    pub pct: f64,
    pub reset: Option<i64>,
}

/// Keep at most this many lines on disk (~7 days at 1 sample/min). Older lines
/// are dropped on load.
const MAX_SAMPLES: usize = 10_000;

/// A drop larger than this (percentage points) between consecutive samples is
/// treated as a window reset rather than noise.
const RESET_DROP: f64 = 1.0;

/// Use at most this many of the most recent in-segment points to fit the rate,
/// so the gradient reflects *recent* behavior rather than the whole window.
const RATE_LOOKBACK: usize = 15;

fn history_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join(".cache/claude-quota/history.jsonl"))
}

/// Append one sample as a JSON line. Best-effort: creates the directory if
/// needed. The file is bounded lazily on [`load`].
pub fn append(sample: &Sample) -> std::io::Result<()> {
    let Some(path) = history_path() else {
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let line = serde_json::to_string(sample)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(f, "{line}")?;
    Ok(())
}

/// Load all samples in chronological order. Malformed lines are skipped. If the
/// file exceeds [`MAX_SAMPLES`] lines it is trimmed to the most recent ones and
/// rewritten, keeping the file bounded over time.
pub fn load() -> Vec<Sample> {
    let Some(path) = history_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut samples: Vec<Sample> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    samples.sort_by_key(|s| s.t);

    if samples.len() > MAX_SAMPLES {
        let start = samples.len() - MAX_SAMPLES;
        samples.drain(0..start);
        // Rewrite the trimmed file; ignore errors (a read-only FS just means the
        // file stays large, which is harmless).
        let mut buf = String::new();
        for s in &samples {
            if let Ok(line) = serde_json::to_string(s) {
                buf.push_str(&line);
                buf.push('\n');
            }
        }
        let _ = std::fs::write(&path, buf);
    }
    samples
}

/// Extract one window's series (by `key`) from a chronological sample list.
pub fn series(samples: &[Sample], key: &str) -> Vec<Point> {
    samples
        .iter()
        .filter_map(|s| {
            s.windows.iter().find(|w| w.key == key).map(|w| Point {
                t: s.t,
                pct: w.pct,
                reset: w.reset,
            })
        })
        .collect()
}

/// True if the transition from `prev` to `cur` crosses a window reset: either
/// the used percentage dropped sharply, or the reset timestamp advanced.
fn is_reset_boundary(prev: &Point, cur: &Point) -> bool {
    if prev.pct - cur.pct > RESET_DROP {
        return true;
    }
    matches!((prev.reset, cur.reset), (Some(p), Some(c)) if c > p)
}

/// The tail of `points` since the most recent window reset. Within this slice
/// the percentage is a single monotonic "consumption ramp", so a slope is
/// meaningful.
pub fn current_segment(points: &[Point]) -> &[Point] {
    let mut start = 0;
    for i in 1..points.len() {
        if is_reset_boundary(&points[i - 1], &points[i]) {
            start = i;
        }
    }
    &points[start..]
}

/// Consumption rate in percentage-points per minute, fitted by least squares
/// over the most recent in-segment points. `None` when there are fewer than two
/// usable points or all share the same timestamp.
pub fn rate_per_min(points: &[Point]) -> Option<f64> {
    let seg = current_segment(points);
    let seg = if seg.len() > RATE_LOOKBACK {
        &seg[seg.len() - RATE_LOOKBACK..]
    } else {
        seg
    };
    if seg.len() < 2 {
        return None;
    }

    // Least-squares slope of pct (y) vs minutes-from-first (x).
    let t0 = seg[0].t;
    let n = seg.len() as f64;
    let (mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0);
    for p in seg {
        let x = (p.t - t0) as f64 / 60.0; // minutes
        let y = p.pct;
        sx += x;
        sy += y;
        sxx += x * x;
        sxy += x * y;
    }
    let denom = n * sxx - sx * sx;
    if denom.abs() < f64::EPSILON {
        return None;
    }
    Some((n * sxy - sx * sy) / denom)
}

/// Minutes until the window hits 100% at the given rate. `None` when the rate is
/// not positive (not being consumed → never exhausts by consumption).
pub fn minutes_to_full(current_pct: f64, rate_per_min: f64) -> Option<f64> {
    if rate_per_min <= 0.0 {
        return None;
    }
    let remaining = (100.0 - current_pct).max(0.0);
    Some(remaining / rate_per_min)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(t: i64, pct: f64) -> Point {
        Point {
            t,
            pct,
            reset: None,
        }
    }

    #[test]
    fn rate_on_linear_ramp() {
        // +2 percentage points every 60s -> 2.0 %/min.
        let pts = vec![pt(0, 10.0), pt(60, 12.0), pt(120, 14.0), pt(180, 16.0)];
        let r = rate_per_min(&pts).unwrap();
        assert!((r - 2.0).abs() < 1e-9, "rate={r}");
    }

    #[test]
    fn fewer_than_two_points_is_none() {
        assert!(rate_per_min(&[]).is_none());
        assert!(rate_per_min(&[pt(0, 5.0)]).is_none());
    }

    #[test]
    fn segment_resets_on_pct_drop() {
        // Ramp up to 80, reset to 2, ramp again. Only the post-reset tail counts.
        let pts = vec![
            pt(0, 40.0),
            pt(60, 80.0),
            pt(120, 2.0), // reset (sharp drop)
            pt(180, 5.0),
            pt(240, 8.0),
        ];
        let seg = current_segment(&pts);
        assert_eq!(seg.len(), 3);
        assert_eq!(seg[0].pct, 2.0);
        let r = rate_per_min(&pts).unwrap();
        assert!((r - 3.0).abs() < 1e-9, "post-reset rate={r}");
    }

    #[test]
    fn segment_resets_when_reset_time_advances() {
        let pts = vec![
            Point {
                t: 0,
                pct: 50.0,
                reset: Some(1000),
            },
            Point {
                t: 60,
                pct: 55.0,
                reset: Some(1000),
            },
            // same pct band but the window rolled over (reset advanced)
            Point {
                t: 120,
                pct: 55.0,
                reset: Some(9000),
            },
            Point {
                t: 180,
                pct: 58.0,
                reset: Some(9000),
            },
        ];
        let seg = current_segment(&pts);
        assert_eq!(seg.len(), 2);
        assert_eq!(seg[0].t, 120);
    }

    #[test]
    fn eta_only_when_consuming() {
        assert!(minutes_to_full(50.0, 0.0).is_none());
        assert!(minutes_to_full(50.0, -1.0).is_none());
        let m = minutes_to_full(80.0, 2.0).unwrap();
        assert!((m - 10.0).abs() < 1e-9, "eta={m}");
    }
}
