//! TUI state, event loop, and drawing. The full-screen panel live-samples the
//! usage endpoint and renders, per rate-limit window, a btop-style braille
//! history graph of the used percentage plus a thinner consumption-rate graph.

use crate::braille::{self, BrailleGraph};
use crate::sample::{self, Msg};
use chrono::{Local, TimeZone, Utc};
use claude_quota_core::history::{self, Point, Sample};
use claude_quota_core::profile;
use claude_quota_core::usage;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

struct App {
    samples: Vec<Sample>,
    since: Duration,
    interval: Duration,
    service: Option<String>,
    plan_display_name: Option<String>,
    sub: Option<String>,
    tier: Option<String>,
    last_update: Option<i64>,
    last_error: Option<String>,
    no_color: bool,
}

/// Run the panel until the user quits (`q` / `Esc` / `Ctrl-C`).
pub fn run(
    terminal: &mut ratatui::DefaultTerminal,
    interval: Duration,
    since_min: u64,
    service: Option<String>,
) -> std::io::Result<()> {
    let mut app = App {
        samples: history::load(),
        since: Duration::from_secs(since_min * 60),
        interval,
        service: service.clone(),
        plan_display_name: None,
        sub: None,
        tier: None,
        last_update: None,
        last_error: None,
        no_color: std::env::var_os("NO_COLOR").is_some(),
    };

    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    sample::spawn(service, interval, tx, stop.clone());

    loop {
        terminal.draw(|f| app.draw(f))?;

        while let Ok(msg) = rx.try_recv() {
            match msg {
                Msg::Ok {
                    sample,
                    plan_display_name,
                    sub,
                    tier,
                } => {
                    app.last_update = Some(sample.t);
                    app.plan_display_name = plan_display_name;
                    app.sub = sub;
                    app.tier = tier;
                    app.last_error = None;
                    app.samples.push(sample);
                }
                Msg::Err(e) => app.last_error = Some(e),
            }
        }

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    match k.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break,
                        _ => {}
                    }
                }
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    Ok(())
}

impl App {
    fn draw(&self, f: &mut Frame) {
        let area = f.area();
        let now = Utc::now().timestamp();

        let plan = profile::plan_display(self.plan_display_name.as_deref(), self.sub.as_deref());
        let tier = self
            .tier
            .as_deref()
            .map(|t| format!(" · {t}"))
            .unwrap_or_default();
        let svc = self
            .samples
            .last()
            .map(|s| s.service.clone())
            .or_else(|| self.service.clone())
            .unwrap_or_default();
        let block = Block::default()
            .borders(Borders::ALL)
            .title(format!(" claude-quota · {plan}{tier} · {svc} "));
        let inner = block.inner(area);
        f.render_widget(block, area);

        // Window list comes from the latest sample, ordered 5h, 7d, Opus, rest.
        let mut keys: Vec<(String, String)> = match self.samples.last() {
            Some(s) => s
                .windows
                .iter()
                .map(|w| (w.key.clone(), w.label.clone()))
                .collect(),
            None => Vec::new(),
        };
        keys.sort_by_key(|(_, l)| label_rank(l));

        if keys.is_empty() {
            let msg = if self.samples.is_empty() {
                "测量中… 正在获取额度"
            } else {
                "未能从 usage 响应解析出限额窗口"
            };
            f.render_widget(Paragraph::new(msg).alignment(Alignment::Center), inner);
            return;
        }

        let n = keys.len() as u16;
        let avail = inner.height.saturating_sub(1); // reserve a footer line
        let per = (avail / n).clamp(3, 8);
        let mut constraints: Vec<Constraint> = vec![Constraint::Length(per); keys.len()];
        constraints.push(Constraint::Min(1)); // footer
        let rows = Layout::vertical(constraints).split(inner);

        let label_w = keys
            .iter()
            .map(|(_, l)| l.chars().count())
            .max()
            .unwrap_or(4)
            .max(4)
            + 1;

        for (i, (key, label)) in keys.iter().enumerate() {
            self.draw_window(f, rows[i], now, key, label, label_w);
        }
        self.draw_footer(f, rows[rows.len() - 1]);
    }

    fn draw_window(
        &self,
        f: &mut Frame,
        area: Rect,
        now: i64,
        key: &str,
        label: &str,
        label_w: usize,
    ) {
        if area.height == 0 {
            return;
        }
        let pts = history::series(&self.samples, key);
        let latest = pts.last().copied();
        let cur_pct = latest.map(|p| p.pct).unwrap_or(0.0);
        let reset = latest.and_then(|p| p.reset);
        let rate = history::rate_per_min(&pts);

        let header = Rect { height: 1, ..area };
        f.render_widget(
            Paragraph::new(self.window_header(
                now,
                label,
                label_w,
                area.width,
                cur_pct,
                reset,
                rate,
            )),
            header,
        );

        let rest = area.height - 1;
        let level_h = rest.min(4);
        let rate_h = (rest - level_h).min(2);

        let t_start = now - self.since.as_secs() as i64;
        // Carry a value forward across a brief blip (a missed sample) but show a
        // real sampling interruption as a gap.
        let max_gap = self.interval.as_secs_f64() * 2.5;
        let level_pts: Vec<(i64, f64)> = pts
            .iter()
            .filter(|p| p.t >= t_start)
            .map(|p| (p.t, p.pct))
            .collect();
        let level_color: fn(f64) -> Color = if self.no_color {
            braille::gray
        } else {
            braille::level_color
        };
        f.render_widget(
            BrailleGraph {
                points: &level_pts,
                t_start,
                t_end: now,
                max: 100.0,
                max_gap,
                baseline: false,
                color: level_color,
            },
            Rect {
                y: area.y + 1,
                height: level_h,
                ..area
            },
        );

        if rate_h > 0 {
            let rate_pts = rate_series(&pts, t_start);
            let rmax = rate_pts
                .iter()
                .map(|(_, v)| *v)
                .fold(0.0_f64, f64::max)
                .max(0.5);
            let rate_color: fn(f64) -> Color = if self.no_color {
                braille::gray
            } else {
                braille::rate_color
            };
            f.render_widget(
                BrailleGraph {
                    points: &rate_pts,
                    t_start,
                    t_end: now,
                    max: rmax,
                    max_gap,
                    baseline: true,
                    color: rate_color,
                },
                Rect {
                    y: area.y + 1 + level_h,
                    height: rate_h,
                    ..area
                },
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn window_header(
        &self,
        now: i64,
        label: &str,
        label_w: usize,
        width: u16,
        pct: f64,
        reset: Option<i64>,
        rate: Option<f64>,
    ) -> Line<'static> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().add_modifier(Modifier::DIM);
        let pct_style = if self.no_color {
            bold
        } else {
            bold.fg(pct_color(pct))
        };

        let (arrow, rate_txt) = match rate {
            None => ("·".to_string(), "测量中".to_string()),
            Some(r) => (arrow_for(r).to_string(), format!("{r:+.1}%/min")),
        };
        let eta = eta_text(pct, reset, rate, now);
        let reset_txt = reset
            .and_then(|r| {
                let target = Utc.timestamp_opt(r, 0).single()?;
                let now_dt = Utc.timestamp_opt(now, 0).single()?;
                let rel = usage::human_until(target, now_dt);
                if rel == "now" {
                    Some("resets now".to_string())
                } else if width >= 76 {
                    let abs = usage::format_reset_local(target, now_dt);
                    Some(format!("resets in {rel} ({abs})"))
                } else {
                    Some(format!("resets in {rel}"))
                }
            })
            .unwrap_or_default();

        Line::from(vec![
            Span::styled(format!("{label:<label_w$}"), bold),
            Span::styled(format!("{pct:>3.0}%"), pct_style),
            Span::raw("  "),
            Span::raw(format!("{arrow} ")),
            Span::styled(format!("{rate_txt:<10}"), dim),
            Span::raw("  "),
            Span::raw(format!("{eta:<16}")),
            Span::styled(reset_txt, dim),
        ])
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let when = self
            .last_update
            .and_then(|t| Utc.timestamp_opt(t, 0).single())
            .map(|d| d.with_timezone(&Local).format("%H:%M:%S").to_string())
            .unwrap_or_else(|| "—".to_string());

        let mut spans = vec![
            Span::styled(" q ", Style::default().add_modifier(Modifier::REVERSED)),
            Span::raw(format!(
                " 退出   每 {}s 采样 · {} 采样点 · 最后更新 {when}",
                self.interval.as_secs(),
                self.samples.len(),
            )),
        ];
        if let Some(e) = &self.last_error {
            spans.push(Span::styled(
                format!("   ⚠ {e}"),
                Style::default().fg(Color::Yellow),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}

/// Instantaneous `%/min` between consecutive in-segment samples, clamped at 0
/// (a reset/drop reads as "no consumption", not negative), filtered to the view.
fn rate_series(pts: &[Point], t_start: i64) -> Vec<(i64, f64)> {
    history::current_segment(pts)
        .windows(2)
        .filter_map(|w| {
            let dt_min = (w[1].t - w[0].t) as f64 / 60.0;
            (dt_min > 0.0 && w[1].t >= t_start)
                .then(|| (w[1].t, ((w[1].pct - w[0].pct) / dt_min).max(0.0)))
        })
        .collect()
}

fn eta_text(pct: f64, reset: Option<i64>, rate: Option<f64>, now: i64) -> String {
    match rate.and_then(|r| history::minutes_to_full(pct, r)) {
        None => "—".to_string(),
        Some(m) => {
            if let Some(rs) = reset {
                let reset_in_min = (rs - now) as f64 / 60.0;
                if reset_in_min > 0.0 && reset_in_min < m {
                    return "reset 前不会耗尽".to_string();
                }
            }
            format!("≈{} 耗尽", fmt_minutes(m))
        }
    }
}

fn fmt_minutes(m: f64) -> String {
    let m = m.round() as i64;
    if m >= 60 {
        format!("{}h{}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

fn arrow_for(rate: f64) -> &'static str {
    if rate <= 0.05 {
        "→"
    } else if rate < 0.5 {
        "↗"
    } else {
        "↑"
    }
}

fn pct_color(pct: f64) -> Color {
    if pct >= 80.0 {
        Color::Red
    } else if pct >= 50.0 {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn label_rank(label: &str) -> u8 {
    match label {
        "5h" => 0,
        "7d" => 1,
        "Opus" => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_quota_core::history::WinSample;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// A synthetic last-hour ramp across 5h / 7d / Opus windows, with an 8-minute
    /// sampling interruption (gap) and a late burst on 5h (a rate spike).
    fn ramp_samples() -> Vec<Sample> {
        let now = Utc::now().timestamp();
        (0..30)
            .filter(|i| !(12..20).contains(i)) // an 8-min interruption -> no-data gap
            .map(|i| {
                let f = i as f64 / 29.0;
                // 5h ramps gently, then bursts in the last few minutes.
                let five_h = if i >= 27 {
                    30.0 + (i - 26) as f64 * 6.0
                } else {
                    4.0 + f * 26.0
                };
                Sample {
                    t: now - (29 - i) * 60,
                    service: "Claude Code-credentials-test".to_string(),
                    windows: vec![
                        win("session", "5h", five_h, now + 3 * 3600),
                        win("weekly_all", "7d", 20.0 + f * 11.0, now + 4 * 86_400),
                        win("weekly_opus", "Opus", 10.0 + f * 32.0, now + 3 * 3600),
                    ],
                }
            })
            .collect()
    }

    fn win(key: &str, label: &str, pct: f64, reset: i64) -> WinSample {
        WinSample {
            key: key.to_string(),
            label: label.to_string(),
            pct,
            reset: Some(reset),
        }
    }

    fn demo_app() -> App {
        App {
            samples: ramp_samples(),
            since: Duration::from_secs(3600),
            interval: Duration::from_secs(60),
            service: None,
            plan_display_name: Some("Ultra".to_string()),
            sub: Some("ultra".to_string()),
            tier: Some("default_claude_max_20x".to_string()),
            last_update: Some(Utc::now().timestamp()),
            last_error: None,
            no_color: true,
        }
    }

    fn frame_to_string(buf: &ratatui::buffer::Buffer) -> String {
        let area = buf.area;
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                out.push_str(buf.cell((x, y)).unwrap().symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_frame_without_panic() {
        let app = demo_app();
        let mut terminal = Terminal::new(TestBackend::new(92, 26)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let text = frame_to_string(terminal.backend().buffer());

        // Visible with: cargo test -p claude-quota-tui -- --nocapture
        println!("\n{text}");

        // Labels, live plan display, and a footer are present, and braille dots were drawn.
        assert!(text.contains("Claude Ultra"), "missing Claude Ultra title");
        assert!(text.contains("5h"), "missing 5h label");
        assert!(text.contains("7d"), "missing 7d label");
        assert!(text.contains("Opus"), "missing Opus label");
        // Footer present (match an ASCII token; CJK glyphs split across wide cells
        // in the test backend's symbol dump).
        assert!(text.contains("60s"), "missing footer");
        assert!(
            text.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c)),
            "no braille dots rendered"
        );
    }
}
