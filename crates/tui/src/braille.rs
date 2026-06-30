//! A btop-style filled braille area graph, rendered straight into a ratatui
//! [`Buffer`]. Each terminal cell is a 2x4 braille dot matrix, so a `W x H` cell
//! area gives `2W x 4H` sub-pixels: each dot-column is filled from the bottom up
//! to its sample's height, and each cell is colored by a value-keyed gradient —
//! the characteristic btop look. Gaps (no sample for a column) stay blank, and a
//! window reset shows as a natural cliff down to the baseline.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::widgets::Widget;

/// A filled gradient area graph over `(time_secs, value)` points.
pub struct BrailleGraph<'a> {
    /// Chronological `(epoch_secs, value)` points; `value` in `0..=max`.
    pub points: &'a [(i64, f64)],
    pub t_start: i64,
    pub t_end: i64,
    pub max: f64,
    /// Longest carry-forward, in seconds: a dot-column more than this past the
    /// nearest preceding sample renders blank, so a sampling interruption shows
    /// as a real gap instead of a flat carried-forward line. Brief blips (a
    /// missed sample) under this threshold are bridged smoothly.
    pub max_gap: f64,
    /// Maps a value fraction (`0.0..=1.0`) to a cell color.
    pub color: fn(f64) -> Color,
}

// Braille dot bit per (column-in-cell, row-in-cell). Dot numbering is
//   1 4 / 2 5 / 3 6 / 7 8  with values 0x01,0x08 / 0x02,0x10 / 0x04,0x20 / 0x40,0x80.
const LEFT: [u8; 4] = [0x01, 0x02, 0x04, 0x40];
const RIGHT: [u8; 4] = [0x08, 0x10, 0x20, 0x80];

impl Widget for BrailleGraph<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.max <= 0.0 {
            return;
        }
        let w = area.width as usize;
        let h = area.height as usize;
        let dot_cols = w * 2;
        let dot_rows = h * 4;
        let span = (self.t_end - self.t_start).max(1) as f64;

        // Step-resample the series onto each dot-column: a column takes the last
        // sample at or before its center time, carried forward only across gaps
        // up to `max_gap`. No preceding sample, or a longer gap (interruption),
        // leaves the column blank.
        let mut col_val = vec![None; dot_cols];
        for (i, slot) in col_val.iter_mut().enumerate() {
            let tc = self.t_start as f64 + (i as f64 + 0.5) / dot_cols as f64 * span;
            let mut chosen: Option<(i64, f64)> = None;
            for &(t, val) in self.points {
                if (t as f64) <= tc {
                    chosen = Some((t, val));
                } else {
                    break;
                }
            }
            *slot = chosen
                .filter(|(t, _)| tc - *t as f64 <= self.max_gap)
                .map(|(_, v)| v);
        }

        for cx in 0..w {
            for cy in 0..h {
                let mut bits = 0u8;
                let mut cell_val = 0.0f64;
                for (sub, dots) in [LEFT, RIGHT].iter().enumerate() {
                    let Some(val) = col_val[cx * 2 + sub] else {
                        continue;
                    };
                    cell_val = cell_val.max(val);
                    let lit = ((val / self.max).clamp(0.0, 1.0) * dot_rows as f64).round() as usize;
                    for (dr, bit) in dots.iter().enumerate() {
                        let from_bottom = dot_rows.saturating_sub(1 + cy * 4 + dr);
                        if from_bottom < lit {
                            bits |= bit;
                        }
                    }
                }
                if bits == 0 {
                    continue;
                }
                let ch = char::from_u32(0x2800 + bits as u32).unwrap_or(' ');
                let color = (self.color)((cell_val / self.max).clamp(0.0, 1.0));
                if let Some(cell) = buf.cell_mut((area.x + cx as u16, area.y + cy as u16)) {
                    let mut tmp = [0u8; 4];
                    cell.set_symbol(ch.encode_utf8(&mut tmp));
                    cell.set_fg(color);
                }
            }
        }
    }
}

fn lerp(a: u8, b: u8, t: f64) -> u8 {
    (a as f64 + (b as f64 - a as f64) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Linear interpolation across an ascending list of `(fraction, rgb)` stops.
fn ramp(stops: &[(f64, (u8, u8, u8))], frac: f64) -> Color {
    let f = frac.clamp(0.0, 1.0);
    let (mut lo, mut hi) = (stops[0], stops[stops.len() - 1]);
    for win in stops.windows(2) {
        if f >= win[0].0 && f <= win[1].0 {
            lo = win[0];
            hi = win[1];
            break;
        }
    }
    let t = ((f - lo.0) / (hi.0 - lo.0).max(1e-9)).clamp(0.0, 1.0);
    Color::Rgb(
        lerp(lo.1 .0, hi.1 .0, t),
        lerp(lo.1 .1, hi.1 .1, t),
        lerp(lo.1 .2, hi.1 .2, t),
    )
}

/// Usage-level color: green (idle) -> yellow -> orange -> red (near limit).
pub fn level_color(frac: f64) -> Color {
    ramp(
        &[
            (0.0, (40, 200, 90)),
            (0.5, (225, 205, 70)),
            (0.8, (232, 150, 45)),
            (1.0, (235, 70, 70)),
        ],
        frac,
    )
}

/// Burn-rate color: cool blue (slow) -> teal -> amber -> red (burning fast).
pub fn rate_color(frac: f64) -> Color {
    ramp(
        &[
            (0.0, (80, 140, 235)),
            (0.45, (80, 205, 180)),
            (0.8, (232, 205, 80)),
            (1.0, (235, 75, 75)),
        ],
        frac,
    )
}

/// Color-disabled fallback (honors `NO_COLOR`).
pub fn gray(_frac: f64) -> Color {
    Color::Gray
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;

    #[test]
    fn full_value_fills_every_cell() {
        let area = Rect::new(0, 0, 4, 2);
        let mut buf = Buffer::empty(area);
        let pts = [(0_i64, 100.0_f64)];
        BrailleGraph {
            points: &pts,
            t_start: 0,
            t_end: 600,
            max: 100.0,
            max_gap: 1e9,
            color: gray,
        }
        .render(area, &mut buf);
        // value == max everywhere -> every dot lit -> full braille cell '⣿'.
        for y in 0..2 {
            for x in 0..4 {
                assert_eq!(buf.cell((x, y)).unwrap().symbol(), "\u{28FF}");
            }
        }
    }

    #[test]
    fn empty_series_draws_nothing() {
        let area = Rect::new(0, 0, 4, 2);
        let mut buf = Buffer::empty(area);
        BrailleGraph {
            points: &[],
            t_start: 0,
            t_end: 600,
            max: 100.0,
            max_gap: 1e9,
            color: gray,
        }
        .render(area, &mut buf);
        for y in 0..2 {
            for x in 0..4 {
                assert_eq!(buf.cell((x, y)).unwrap().symbol(), " ");
            }
        }
    }

    #[test]
    fn gap_blanks_columns_past_max_gap() {
        // One sample at t=0, then nothing. With a 120s carry-forward limit, only
        // columns whose time is within 120s of t=0 are filled; the rest (the
        // "interruption") stay blank.
        let area = Rect::new(0, 0, 10, 1); // 20 dot-cols over 600s -> 30s each
        let mut buf = Buffer::empty(area);
        let pts = [(0_i64, 100.0_f64)];
        BrailleGraph {
            points: &pts,
            t_start: 0,
            t_end: 600,
            max: 100.0,
            max_gap: 120.0,
            color: gray,
        }
        .render(area, &mut buf);
        // cx=0 covers dot-col centers 15s/45s (<=120) -> filled.
        assert_eq!(buf.cell((0, 0)).unwrap().symbol(), "\u{28FF}");
        // cx=9 covers ~570s (>120) -> blank gap.
        assert_eq!(buf.cell((9, 0)).unwrap().symbol(), " ");
    }
}
