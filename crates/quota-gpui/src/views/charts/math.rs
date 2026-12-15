use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate};
use gpui::{point, px, Font, FontWeight, Hsla, SharedString, TextRun, Window};
use quota_core::model::{DailyPointView, TpsSamplePoint};

use crate::theme::mono_font_family;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// Paints a single crisp text label inside a GPUI canvas paint callback.
#[allow(clippy::too_many_arguments)]
pub fn paint_canvas_text(
    text: impl Into<SharedString>,
    x: f32,
    y: f32,
    font_size: f32,
    color: Hsla,
    align: TextAlign,
    mono: bool,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let text = text.into();
    if text.is_empty() {
        return;
    }
    let mut font: Font = window.text_style().font();
    if mono {
        font.family = SharedString::from(mono_font_family());
    }
    font.weight = FontWeight::NORMAL;
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text, px(font_size), &[run], None);
    let line_w: f32 = line.width.into();
    let draw_x = match align {
        TextAlign::Left => x,
        TextAlign::Center => x - line_w * 0.5,
        TextAlign::Right => x - line_w,
    };
    let line_height = px(font_size * 1.25);
    let _ = line.paint(point(px(draw_x), px(y)), line_height, window, cx);
}

/// Computes clean 1 / 2 / 2.5 / 5 × 10^n tick steps from 0 up to >= `max_val`.
pub fn nice_ticks(max_val: f64, target_steps: usize) -> (f64, Vec<f64>) {
    let steps = target_steps.clamp(2, 8);
    if !max_val.is_finite() || max_val <= 0.0 {
        return (1.0, vec![0.0, 0.5, 1.0]);
    }
    let raw_step = max_val / steps as f64;
    let mag = 10.0_f64.powf(raw_step.log10().floor());
    let norm = raw_step / mag;
    let nice_norm = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    let step = nice_norm * mag;
    let top = (max_val / step).ceil().max(1.0) * step;
    let mut ticks = Vec::new();
    let count = (top / step).round() as usize;
    for i in 0..=count {
        ticks.push(i as f64 * step);
    }
    (top, ticks)
}

/// Computes the 5-sample duration-weighted moving mean matching `DashboardAnalytics.tsx`.
pub fn compute_tps_moving_mean(samples: &[TpsSamplePoint], window_size: usize) -> Vec<f64> {
    let win = window_size.max(1);
    let mut out = Vec::with_capacity(samples.len());
    for i in 0..samples.len() {
        let start = i.saturating_sub(win - 1);
        let slice = &samples[start..=i];
        let mut total_tokens: f64 = 0.0;
        let mut total_secs: f64 = 0.0;
        for pt in slice {
            if pt.duration_secs.is_finite() && pt.duration_secs > 0.0 {
                total_tokens += pt.output_tokens as f64;
                total_secs += pt.duration_secs;
            }
        }
        let mean = if total_secs > 0.0 {
            total_tokens / total_secs
        } else {
            samples[i].tps
        };
        out.push(mean);
    }
    out
}

#[derive(Clone, Debug)]
pub struct HeatmapCell {
    pub date: String,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub cost_cny: f64,
    pub requests: u64,
    pub has_point: bool,
    pub out_of_retention: bool,
}

/// Builds a Monday-aligned week-column × 7-row heatmap grid covering `days` calendar days ending on `local_date`.
pub fn build_heatmap_grid_days(
    daily: &[DailyPointView],
    local_date: &str,
    usage_history_from: &str,
    days: i64,
) -> (Vec<Vec<Option<HeatmapCell>>>, u64) {
    let span = days.max(7);
    let end_date = NaiveDate::parse_from_str(local_date, "%Y-%m-%d")
        .unwrap_or_else(|_| chrono::Local::now().date_naive());
    let start_date = end_date - Duration::days(span - 1);
    let by_date: HashMap<&str, &DailyPointView> =
        daily.iter().map(|d| (d.date.as_str(), d)).collect();
    let mut max_tokens = 0;

    // Align first week column to Monday.
    let leading_blanks = start_date.weekday().num_days_from_monday() as usize;
    let mut flat: Vec<Option<HeatmapCell>> = vec![None; leading_blanks];
    let mut cur = start_date;
    while cur <= end_date {
        let date_str = cur.format("%Y-%m-%d").to_string();
        let point = by_date.get(date_str.as_str()).copied();
        let out_of_retention = point.is_none()
            && !usage_history_from.is_empty()
            && date_str.as_str() < usage_history_from;
        let total_tokens = point.map_or(0, |p| p.total_tokens);
        max_tokens = max_tokens.max(total_tokens);
        flat.push(Some(HeatmapCell {
            date: date_str,
            total_tokens,
            cost_usd: point.map_or(0.0, |p| p.cost_usd),
            cost_cny: point.map_or(0.0, |p| p.cost_cny),
            requests: point.map_or(0, |p| p.requests),
            has_point: point.is_some(),
            out_of_retention,
        }));
        cur += Duration::days(1);
    }

    let mut cols = Vec::with_capacity(((span as usize) + 7) / 7 + 1);
    let mut cells = flat.into_iter();
    while cells.len() > 0 {
        let column = (0..7).map(|_| cells.next().flatten()).collect();
        cols.push(column);
    }
    (cols, max_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quota_core::model::ServiceTier;

    #[test]
    fn nice_ticks_produces_clean_monotone_bounds() {
        let (top, ticks) = nice_ticks(63.4, 4);
        assert!(top >= 63.4);
        assert_eq!(ticks.first().copied(), Some(0.0));
        assert_eq!(ticks.last().copied(), Some(top));
        assert!(ticks.windows(2).all(|w| w[1] > w[0]));

        let (zero_top, zero_ticks) = nice_ticks(0.0, 4);
        assert_eq!(zero_top, 1.0);
        assert_eq!(zero_ticks.len(), 3);
    }

    #[test]
    fn moving_mean_is_duration_weighted_over_window() {
        let samples = vec![
            TpsSamplePoint {
                timestamp_ms: 1,
                model: "m".into(),
                service_tier: ServiceTier::Standard,
                tps: 100.0,
                output_tokens: 100,
                duration_secs: 1.0,
            },
            TpsSamplePoint {
                timestamp_ms: 2,
                model: "m".into(),
                service_tier: ServiceTier::Standard,
                tps: 50.0,
                output_tokens: 200,
                duration_secs: 4.0,
            },
        ];
        let means = compute_tps_moving_mean(&samples, 5);
        assert!((means[0] - 100.0).abs() < 1e-6);
        // (100 + 200) / (1 + 4) = 60.0 (not arithmetic mean 75.0)
        assert!((means[1] - 60.0).abs() < 1e-6);
    }

    #[test]
    fn heatmap_ranges_end_on_local_date_and_exclude_future_usage() {
        let mut daily = vec![DailyPointView {
            date: "2026-12-13".into(),
            cost_usd: 12.5,
            cost_cny: 90.0,
            total_tokens: 500_000,
            input_tokens: 400_000,
            output_tokens: 100_000,
            requests: 20,
            cache_hit_rate_pct: 80.0,
        }];
        daily.push(DailyPointView {
            date: "2026-12-14".into(),
            total_tokens: 900_000,
            ..daily[0].clone()
        });
        for days in [90, 180, 365] {
            let (cols, max_tok) = build_heatmap_grid_days(&daily, "2026-12-13", "2026-09-14", days);
            assert_eq!(max_tok, 500_000);
            assert!(cols.iter().all(|column| column.len() == 7));
            let cells: Vec<_> = cols.iter().flatten().flatten().collect();
            assert_eq!(cells.len(), days as usize);
            let last = cells.last().unwrap();
            assert_eq!(last.date, "2026-12-13");
            assert!(last.has_point);
            assert!(!last.out_of_retention);
            assert_eq!(cells[0].out_of_retention, days > 90);
        }
    }
}
