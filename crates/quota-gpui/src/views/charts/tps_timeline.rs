use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, AnyElement, Bounds, FontWeight, MouseMoveEvent,
    PathBuilder, Pixels, Point, Window,
};
use quota_core::model::TpsSamplePoint;

use crate::format::{
    format_duration_ms, format_month_day_time, format_month_day_time_sec, format_tokens, format_tps,
};
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::charts::math::{
    compute_tps_moving_mean, nice_ticks, paint_canvas_text, TextAlign,
};

const PAD_LEFT: f32 = 52.0;
const PAD_RIGHT: f32 = 22.0;
const PAD_TOP: f32 = 12.0;
const PAD_BOTTOM: f32 = 28.0;
pub const CHART_HEIGHT: f32 = 226.0;

#[allow(clippy::too_many_arguments)]
pub fn render_tps_timeline_chart(
    samples: &[TpsSamplePoint],
    p50: Option<f64>,
    p90: Option<f64>,
    hovered_idx: Option<usize>,
    plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    palette: &ThemePalette,
    on_hover: impl Fn(Option<usize>, &mut Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    if samples.is_empty() {
        return div()
            .w_full()
            .h(px(CHART_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.5))
            .text_color(palette.text_muted)
            .child("近 7 天暂无带输出计时的 TPS 样本")
            .into_any_element();
    }

    let moving_means = compute_tps_moving_mean(samples, 5);
    let min_ts = samples.iter().map(|s| s.timestamp_ms).min().unwrap_or(0);
    let max_ts = samples
        .iter()
        .map(|s| s.timestamp_ms)
        .max()
        .unwrap_or(min_ts);
    let ts_span = (max_ts - min_ts).max(1) as f64;

    let mut max_tps = samples
        .iter()
        .map(|s| s.tps)
        .chain(moving_means.iter().copied())
        .fold(0.0_f64, f64::max);
    if let Some(v) = p90.filter(|v| v.is_finite()) {
        max_tps = max_tps.max(v);
    }
    if let Some(v) = p50.filter(|v| v.is_finite()) {
        max_tps = max_tps.max(v);
    }
    let (top_tps, ticks) = nice_ticks((max_tps * 1.1).max(10.0), 4);

    let pts_data: Vec<(i64, f64, f64)> = samples
        .iter()
        .zip(moving_means.iter())
        .map(|(s, &m)| (s.timestamp_ms, s.tps, m))
        .collect();

    let bounds_paint = Rc::clone(&plot_bounds);
    let bounds_move = Rc::clone(&plot_bounds);
    let pal = *palette;
    let pts_paint = Rc::new(pts_data);
    let pts_move = Rc::clone(&pts_paint);
    let on_move_cb = on_hover.clone();
    let on_exit_cb = on_hover;

    let chart_canvas = canvas(
        move |bounds, _window, _cx| {
            bounds_paint.set(bounds);
        },
        move |bounds: Bounds<Pixels>, (), window, cx| {
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            let plot_x = ox + PAD_LEFT;
            let plot_y = oy + PAD_TOP;
            let plot_w = (w - PAD_LEFT - PAD_RIGHT).max(24.0);
            let plot_h = (h - PAD_TOP - PAD_BOTTOM).max(24.0);
            let bottom_y = plot_y + plot_h;

            let to_x = |ts: i64| -> f32 {
                if max_ts == min_ts {
                    plot_x + plot_w * 0.5
                } else {
                    plot_x + (((ts - min_ts) as f64 / ts_span).clamp(0.0, 1.0) as f32) * plot_w
                }
            };
            let to_y =
                |v: f64| -> f32 { bottom_y - ((v / top_tps).clamp(0.0, 1.0) as f32) * plot_h };

            // Grid lines + Y labels
            for &tick in &ticks {
                let y = to_y(tick);
                let mut dash = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
                dash.move_to(point(px(plot_x), px(y)));
                dash.line_to(point(px(plot_x + plot_w), px(y)));
                if let Ok(path) = dash.build() {
                    window.paint_path(path, pal.chart_grid);
                }
                paint_canvas_text(
                    format!("{:.0}", tick),
                    plot_x - 8.0,
                    y - 6.0,
                    10.5,
                    pal.chart_axis,
                    TextAlign::Right,
                    true,
                    window,
                    cx,
                );
            }

            // P50-P90 reference band (or dashed line if equal)
            if let (Some(lo), Some(hi)) =
                (p50.filter(|v| v.is_finite()), p90.filter(|v| v.is_finite()))
            {
                let y_hi = to_y(hi.max(lo));
                let y_lo = to_y(lo.min(hi));
                if (y_lo - y_hi).abs() >= 1.5 {
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(px(plot_x), px(y_hi)),
                            size: size(px(plot_w), px(y_lo - y_hi)),
                        },
                        pal.good_soft_bg,
                    ));
                    for y_edge in [y_hi, y_lo] {
                        let mut edge = PathBuilder::stroke(px(1.0)).dash_array(&[px(4.0), px(4.0)]);
                        edge.move_to(point(px(plot_x), px(y_edge)));
                        edge.line_to(point(px(plot_x + plot_w), px(y_edge)));
                        if let Ok(path) = edge.build() {
                            window.paint_path(path, pal.good_soft_border);
                        }
                    }
                    let tag = format!(
                        "P50–P90 ({}–{} t/s)",
                        format_tps(Some(lo)),
                        format_tps(Some(hi))
                    );
                    let tag_w = tag.len() as f32 * 6.0 + 12.0;
                    let tag_h = 17.0;
                    let pill_x = plot_x + 6.0;
                    let pill_y = plot_y + 2.0;
                    window.paint_quad(
                        fill(
                            Bounds {
                                origin: point(px(pill_x), px(pill_y)),
                                size: size(px(tag_w), px(tag_h)),
                            },
                            pal.chart_tooltip_bg,
                        )
                        .corner_radii(px(4.5))
                        .border_widths(px(1.0))
                        .border_color(pal.good_soft_border),
                    );
                    paint_canvas_text(
                        tag,
                        pill_x + 6.0,
                        pill_y + 2.5,
                        10.0,
                        pal.text_good,
                        TextAlign::Left,
                        true,
                        window,
                        cx,
                    );
                } else {
                    let mut dash = PathBuilder::stroke(px(1.2)).dash_array(&[px(4.0), px(3.0)]);
                    dash.move_to(point(px(plot_x), px(y_lo)));
                    dash.line_to(point(px(plot_x + plot_w), px(y_lo)));
                    if let Ok(path) = dash.build() {
                        window.paint_path(path, pal.text_good);
                    }
                }
            }

            // X axis time ticks (5 evenly spaced)
            let x_tick_count = if max_ts == min_ts { 1 } else { 5 };
            for i in 0..x_tick_count {
                let frac = if x_tick_count == 1 {
                    0.5
                } else {
                    i as f64 / (x_tick_count - 1) as f64
                };
                let ts = min_ts + (ts_span * frac).round() as i64;
                let x = plot_x + (frac as f32) * plot_w;
                let align = if i == 0 && x_tick_count > 1 {
                    TextAlign::Left
                } else if i + 1 == x_tick_count && x_tick_count > 1 {
                    TextAlign::Right
                } else {
                    TextAlign::Center
                };
                paint_canvas_text(
                    format_month_day_time(ts),
                    x,
                    bottom_y + 8.0,
                    10.0,
                    pal.chart_axis,
                    align,
                    true,
                    window,
                    cx,
                );
            }

            // Hovered vertical crosshair
            if let Some(idx) = hovered_idx
                && let Some(&(ts, _, _)) = pts_paint.get(idx)
            {
                let x = to_x(ts);
                let mut vline = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
                vline.move_to(point(px(x), px(plot_y)));
                vline.line_to(point(px(x), px(bottom_y)));
                if let Ok(path) = vline.build() {
                    window.paint_path(path, pal.border_strong);
                }
            }

            // Moving average smooth polyline
            if pts_paint.len() > 1 {
                let mut line = PathBuilder::stroke(px(2.0));
                let first = pts_paint[0];
                line.move_to(point(px(to_x(first.0)), px(to_y(first.2))));
                for &(ts, _, mean) in &pts_paint[1..] {
                    line.line_to(point(px(to_x(ts)), px(to_y(mean))));
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, pal.spark_good);
                }
            }

            // Scatter points
            for (idx, &(ts, tps, _)) in pts_paint.iter().enumerate() {
                let pt: Point<Pixels> = point(px(to_x(ts)), px(to_y(tps)));
                let is_hov = hovered_idx == Some(idx);
                let r = px(if is_hov { 4.5 } else { 2.6 });
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(pt.x - r, pt.y - r),
                            size: size(r * 2.0, r * 2.0),
                        },
                        if is_hov {
                            pal.brand_agy
                        } else {
                            pal.chart_dot_tps
                        },
                    )
                    .corner_radii(r),
                );
            }
        },
    )
    .w_full()
    .h(px(CHART_HEIGHT));

    let mut container = div()
        .id("tps-timeline-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT))
        .on_mouse_move(move |ev: &MouseMoveEvent, window, cx| {
            let b = bounds_move.get();
            let ox: f32 = b.origin.x.into();
            let oy: f32 = b.origin.y.into();
            let w: f32 = b.size.width.into();
            let h: f32 = b.size.height.into();
            let mx: f32 = ev.position.x.into();
            let my: f32 = ev.position.y.into();
            let plot_x = ox + PAD_LEFT;
            let plot_y = oy + PAD_TOP;
            let plot_w = (w - PAD_LEFT - PAD_RIGHT).max(1.0);
            let plot_h = (h - PAD_TOP - PAD_BOTTOM).max(1.0);
            let next = if mx >= plot_x
                && mx <= plot_x + plot_w
                && my >= plot_y
                && my <= plot_y + plot_h
                && !pts_move.is_empty()
            {
                let mut best: Option<(usize, f32)> = None;
                for (idx, &(ts, _, _)) in pts_move.iter().enumerate() {
                    let x = if max_ts == min_ts {
                        plot_x + plot_w * 0.5
                    } else {
                        plot_x + (((ts - min_ts) as f64 / ts_span).clamp(0.0, 1.0) as f32) * plot_w
                    };
                    let d = (mx - x).abs();
                    if best.is_none_or(|(_, bd)| d < bd) {
                        best = Some((idx, d));
                    }
                }
                best.map(|(i, _)| i)
            } else {
                None
            };
            on_move_cb(next, window, cx);
        })
        .on_hover(move |hovered, window, cx| {
            if !hovered {
                on_exit_cb(None, window, cx);
            }
        })
        .child(chart_canvas);

    if let Some(idx) = hovered_idx
        && let Some(sample) = samples.get(idx)
    {
        let mean = moving_means.get(idx).copied().unwrap_or(sample.tps);
        let b = plot_bounds.get();
        let w: f32 = b.size.width.into();
        let plot_w = (w - PAD_LEFT - PAD_RIGHT).max(100.0);
        let x_local = if max_ts == min_ts {
            PAD_LEFT + plot_w * 0.5
        } else {
            PAD_LEFT
                + (((sample.timestamp_ms - min_ts) as f64 / ts_span).clamp(0.0, 1.0) as f32)
                    * plot_w
        };
        let place_left = x_local > w * 0.56;

        container = container.child(
            div()
                .absolute()
                .top(px(8.0))
                .when(place_left, |el| {
                    el.right(px((w - x_local + 12.0).max(12.0)))
                })
                .when(!place_left, |el| {
                    el.left(px((x_local + 12.0).max(PAD_LEFT)))
                })
                .min_w(px(210.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(palette.chart_tooltip_border)
                .bg(palette.chart_tooltip_bg)
                .px(px(10.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .gap(px(3.5))
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(format_month_day_time_sec(sample.timestamp_ms)),
                )
                .child(tps_row(
                    "单次实测 TPS",
                    format!("{} t/s", format_tps(Some(sample.tps))),
                    palette.chart_dot_tps,
                    palette,
                ))
                .child(tps_row(
                    "5 次滑动均速",
                    format!("{} t/s", format_tps(Some(mean))),
                    palette.spark_good,
                    palette,
                ))
                .child(tps_row(
                    "输出 / 耗时",
                    format!(
                        "{} · {}",
                        format_tokens(sample.output_tokens, true),
                        format_duration_ms(Some(sample.duration_secs * 1000.0))
                    ),
                    palette.text_secondary,
                    palette,
                )),
        );
    }

    container.into_any_element()
}

fn tps_row(
    label: &'static str,
    val: String,
    val_color: gpui::Hsla,
    palette: &ThemePalette,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .justify_between()
        .gap(px(8.0))
        .text_size(px(11.0))
        .child(div().text_color(palette.text_secondary).child(label))
        .child(
            div()
                .font_family(mono_font_family())
                .font_weight(FontWeight::MEDIUM)
                .text_color(val_color)
                .child(val),
        )
}
