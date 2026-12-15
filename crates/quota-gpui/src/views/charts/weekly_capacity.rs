use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, linear_color_stop, linear_gradient, point, prelude::*, px, size, AnyElement,
    Bounds, Corners, FontWeight, MouseMoveEvent, PathBuilder, Pixels, Point, Window,
};
use quota_core::model::{CurrencyMode, ProviderId, WeeklyCyclePoint};

use crate::format::{
    format_cycle_range, format_money, format_money_compact, format_rate_per_m, format_tokens,
    format_u64_commas,
};
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::charts::math::{nice_ticks, paint_canvas_text, TextAlign};
use crate::views::panel::CapacityRightMetric;

const PAD_LEFT: f32 = 56.0;
const PAD_RIGHT: f32 = 58.0;
const PAD_TOP: f32 = 14.0;
const PAD_BOTTOM: f32 = 30.0;
pub const CHART_HEIGHT: f32 = 256.0;

pub fn cycle_unit_price_per_m(pt: &WeeklyCyclePoint) -> Option<f64> {
    let tok = pt.used_total_tokens?;
    if tok == 0 || pt.used_cost_usd <= 0.0 || !pt.used_cost_usd.is_finite() {
        return None;
    }
    Some(pt.used_cost_usd / (tok as f64 / 1_000_000.0))
}

#[allow(clippy::too_many_arguments)]
pub fn render_weekly_capacity_chart(
    provider: ProviderId,
    weeks: &[WeeklyCyclePoint],
    baseline_usd: Option<f64>,
    fx: f64,
    currency: CurrencyMode,
    right_metric: CapacityRightMetric,
    hovered_idx: Option<usize>,
    plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    palette: &ThemePalette,
    on_hover: impl Fn(Option<usize>, &mut Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    if weeks.is_empty() {
        return div()
            .w_full()
            .h(px(CHART_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.5))
            .text_color(palette.text_muted)
            .child("暂无历史周额度周期记录")
            .into_any_element();
    }

    let bar_color = match provider {
        ProviderId::Antigravity => palette.chart_bar_agy,
        ProviderId::Codex => palette.chart_bar_cdx,
    };

    let mut max_left = baseline_usd.unwrap_or(0.0);
    let mut max_right = 0.0_f64;
    let mut rows: Vec<(String, Option<f64>, f64, Option<f64>)> = Vec::with_capacity(weeks.len());
    let uses_totals = weeks
        .iter()
        .any(|pt| pt.inferred_full_week_total_tokens.is_some());
    for pt in weeks {
        let inferred_usd = pt.inferred_full_week_usd;
        if let Some(v) = inferred_usd.filter(|v| v.is_finite()) {
            max_left = max_left.max(v);
        }
        let right_val = match right_metric {
            CapacityRightMetric::Tokens => if uses_totals {
                pt.inferred_full_week_total_tokens
            } else {
                pt.inferred_full_week_input_tokens
            }
            .map(|t| t as f64),
            CapacityRightMetric::UnitPrice => cycle_unit_price_per_m(pt),
        };
        if let Some(v) = right_val.filter(|v| v.is_finite()) {
            max_right = max_right.max(v);
        }
        rows.push((
            pt.label.clone(),
            inferred_usd,
            pt.cache_hit_rate_pct,
            right_val,
        ));
    }

    let (top_left, left_ticks) = nice_ticks(max_left.max(10.0), 4);
    let (top_right, right_ticks) = nice_ticks(max_right.max(1.0), 4);
    let count = rows.len();

    let bounds_paint = Rc::clone(&plot_bounds);
    let bounds_move = Rc::clone(&plot_bounds);
    let pal = *palette;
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

            // Left ticks & horizontal gridlines
            for &tick in &left_ticks {
                let frac = (tick / top_left).clamp(0.0, 1.0) as f32;
                let y = bottom_y - frac * plot_h;
                let mut dash = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
                dash.move_to(point(px(plot_x), px(y)));
                dash.line_to(point(px(plot_x + plot_w), px(y)));
                if let Ok(path) = dash.build() {
                    window.paint_path(path, pal.chart_grid);
                }
                paint_canvas_text(
                    format_money_compact(tick, fx, currency),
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

            // Right ticks (Tokens or UnitPrice)
            for &tick in &right_ticks {
                let frac = (tick / top_right).clamp(0.0, 1.0) as f32;
                let y = bottom_y - frac * plot_h;
                let label = match right_metric {
                    CapacityRightMetric::Tokens => format_tokens(tick.round() as u64, true),
                    CapacityRightMetric::UnitPrice => format_rate_per_m(tick),
                };
                paint_canvas_text(
                    label,
                    plot_x + plot_w + 8.0,
                    y - 6.0,
                    10.5,
                    pal.chart_line_tokens,
                    TextAlign::Left,
                    true,
                    window,
                    cx,
                );
            }

            let col_w = plot_w / count as f32;
            let bar_w = (col_w * 0.44).clamp(8.0, 34.0);
            let label_stride = if count > 14 {
                3
            } else if count > 8 {
                2
            } else {
                1
            };

            // Bars + hover highlight
            let mut cache_pts: Vec<Point<Pixels>> = Vec::with_capacity(count);
            let mut right_pts: Vec<Option<Point<Pixels>>> = Vec::with_capacity(count);

            for (idx, (label, inferred_usd, cache_pct, right_val)) in rows.iter().enumerate() {
                let cx_col = plot_x + (idx as f32 + 0.5) * col_w;
                if hovered_idx == Some(idx) {
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(px(plot_x + idx as f32 * col_w), px(plot_y)),
                            size: size(px(col_w), px(plot_h)),
                        },
                        pal.bg_surface_hover,
                    ));
                }
                if let Some(usd) = inferred_usd.filter(|v| v.is_finite() && *v > 0.0) {
                    let bar_h = ((usd / top_left).clamp(0.0, 1.0) as f32) * plot_h;
                    let rect = Bounds {
                        origin: point(px(cx_col - bar_w * 0.5), px(bottom_y - bar_h)),
                        size: size(px(bar_w), px(bar_h)),
                    };
                    let mut bar_bottom = bar_color;
                    bar_bottom.a *= 0.76;
                    let bg = linear_gradient(
                        180.0,
                        linear_color_stop(bar_color, 0.0),
                        linear_color_stop(bar_bottom, 1.0),
                    );
                    window.paint_quad(fill(rect, bg).corner_radii(Corners {
                        top_left: px(4.0),
                        top_right: px(4.0),
                        bottom_left: px(0.0),
                        bottom_right: px(0.0),
                    }));
                }
                let cy = bottom_y - ((*cache_pct / 100.0).clamp(0.0, 1.0) as f32) * plot_h;
                cache_pts.push(point(px(cx_col), px(cy)));

                let rpt = right_val.filter(|v| v.is_finite()).map(|v| {
                    let ry = bottom_y - ((v / top_right).clamp(0.0, 1.0) as f32) * plot_h;
                    point(px(cx_col), px(ry))
                });
                right_pts.push(rpt);

                if idx % label_stride == 0 || idx + 1 == count {
                    paint_canvas_text(
                        label.clone(),
                        cx_col,
                        bottom_y + 8.0,
                        10.5,
                        pal.chart_axis,
                        TextAlign::Center,
                        true,
                        window,
                        cx,
                    );
                }
            }

            // Keep the value in the legend so data series can cross the baseline freely.
            if let Some(base) = baseline_usd.filter(|v| v.is_finite() && *v > 0.0) {
                let by = bottom_y - ((base / top_left).clamp(0.0, 1.0) as f32) * plot_h;
                let mut ref_line = PathBuilder::stroke(px(1.4)).dash_array(&[px(5.0), px(4.0)]);
                ref_line.move_to(point(px(plot_x), px(by)));
                ref_line.line_to(point(px(plot_x + plot_w), px(by)));
                if let Ok(path) = ref_line.build() {
                    window.paint_path(path, pal.text_good);
                }
            }

            // Cache hit rate solid line (amber/warn)
            if cache_pts.len() > 1 {
                let mut line = PathBuilder::stroke(px(1.8));
                line.move_to(cache_pts[0]);
                for &pt in &cache_pts[1..] {
                    line.line_to(pt);
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, pal.spark_warn);
                }
            }
            for &pt in &cache_pts {
                let r = px(3.2);
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(pt.x - r, pt.y - r),
                            size: size(r * 2.0, r * 2.0),
                        },
                        pal.spark_warn,
                    )
                    .corner_radii(r)
                    .border_widths(px(1.0))
                    .border_color(pal.chart_tooltip_bg),
                );
            }

            // Right-axis metric dashed line (sky blue)
            let valid_right: Vec<Point<Pixels>> = right_pts.iter().copied().flatten().collect();
            if valid_right.len() > 1 {
                let mut line = PathBuilder::stroke(px(1.8)).dash_array(&[px(4.0), px(3.0)]);
                line.move_to(valid_right[0]);
                for &pt in &valid_right[1..] {
                    line.line_to(pt);
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, pal.chart_line_tokens);
                }
            }
            for &pt in &valid_right {
                let r = px(3.2);
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(pt.x - r, pt.y - r),
                            size: size(r * 2.0, r * 2.0),
                        },
                        pal.chart_line_tokens,
                    )
                    .corner_radii(r)
                    .border_widths(px(1.0))
                    .border_color(pal.chart_tooltip_bg),
                );
            }
        },
    )
    .w_full()
    .h(px(CHART_HEIGHT));

    let mut container = div()
        .id("weekly-capacity-chart")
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
                && count > 0
            {
                let idx = (((mx - plot_x) / plot_w) * count as f32).floor() as isize;
                Some(idx.clamp(0, count as isize - 1) as usize)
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

    // Rich WeeklyCycleTooltip
    if let Some(idx) = hovered_idx
        && let Some(pt) = weeks.get(idx)
    {
        let b = plot_bounds.get();
        let w: f32 = b.size.width.into();
        let plot_w = (w - PAD_LEFT - PAD_RIGHT).max(120.0);
        let col_x = PAD_LEFT + ((idx as f32 + 0.5) / count.max(1) as f32) * plot_w;
        let place_left = col_x > w * 0.52;

        let used_tok = pt.used_total_tokens.unwrap_or(pt.used_input_tokens);
        let full_tok = pt
            .inferred_full_week_total_tokens
            .or(pt.inferred_full_week_input_tokens);
        let unit_price = cycle_unit_price_per_m(pt);

        let mut tip = div()
            .absolute()
            .top(px(6.0))
            .when(place_left, |el| el.right(px((w - col_x + 14.0).max(12.0))))
            .when(!place_left, |el| el.left(px((col_x + 14.0).max(PAD_LEFT))))
            .w(px(274.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(palette.chart_tooltip_border)
            .bg(palette.chart_tooltip_bg)
            .px(px(11.0))
            .py(px(9.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(format_cycle_range(pt.cycle_start_ms, pt.cycle_end_ms)),
                    )
                    .child(
                        div()
                            .rounded(px(4.0))
                            .bg(if pt.is_current {
                                palette.brand_agy_soft
                            } else {
                                palette.bg_surface
                            })
                            .px(px(5.0))
                            .py(px(1.0))
                            .text_size(px(10.0))
                            .text_color(if pt.is_current {
                                palette.brand_agy_text
                            } else {
                                palette.text_secondary
                            })
                            .child(if pt.is_current {
                                "进行中"
                            } else {
                                "已归档"
                            }),
                    ),
            )
            .when_some(pt.plan_tier.as_ref(), |tip, plan| {
                tip.child(kv_row(
                    "套餐",
                    plan.to_ascii_uppercase(),
                    palette.text_primary,
                    palette,
                ))
            })
            .child(kv_row(
                "已用额度 / 请求",
                format!(
                    "{:.1}% · {} 次",
                    pt.max_used_percent,
                    pt.requests
                        .map(format_u64_commas)
                        .unwrap_or_else(|| "—".into())
                ),
                palette.text_primary,
                palette,
            ))
            .child(kv_row(
                "已用等效估值",
                format_money(
                    Some(pt.used_cost_usd),
                    Some(pt.used_cost_usd * fx),
                    currency,
                ),
                palette.text_primary,
                palette,
            ))
            .child(kv_row(
                "反推 100% 周估值",
                format_money(
                    pt.inferred_full_week_usd,
                    pt.inferred_full_week_usd.map(|u| u * fx),
                    currency,
                ),
                palette.text_info,
                palette,
            ))
            .child(kv_row(
                if pt.used_total_tokens.is_some() {
                    "已用 / 反推满周 Token"
                } else {
                    "已用 / 满周输入 Token"
                },
                format!(
                    "{} / {}",
                    format_tokens(used_tok, true),
                    full_tok
                        .map(|t| format_tokens(t, true))
                        .unwrap_or_else(|| "—".into())
                ),
                palette.text_primary,
                palette,
            ))
            .child(kv_row(
                "综合均价 · 缓存率",
                format!(
                    "{} · {:.1}%",
                    unit_price
                        .map(|n| format!("{}/M", format_rate_per_m(n)))
                        .unwrap_or_else(|| "—".into()),
                    pt.cache_hit_rate_pct
                ),
                palette.text_warn,
                palette,
            ));

        if !pt.models.is_empty() {
            let mut models_box = div()
                .border_t_1()
                .border_color(palette.border_inner)
                .pt(px(4.0))
                .flex()
                .flex_col()
                .gap(px(2.0));
            for m in pt.models.iter().take(3) {
                models_box = models_box.child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .gap(px(6.0))
                        .text_size(px(10.5))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(palette.text_secondary)
                                .child(m.display_name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono_font_family())
                                .text_color(palette.text_primary)
                                .child(format!("{:.1}%", m.cost_share_pct)),
                        ),
                );
            }
            tip = tip.child(models_box);
        }

        container = container.child(tip);
    }

    container.into_any_element()
}

fn kv_row(
    label: &'static str,
    val: String,
    val_color: gpui::Hsla,
    palette: &ThemePalette,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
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
