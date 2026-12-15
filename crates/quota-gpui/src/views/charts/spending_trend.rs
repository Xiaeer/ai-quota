use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, linear_color_stop, linear_gradient, point, prelude::*, px, size, AnyElement,
    Bounds, Corners, FontWeight, MouseMoveEvent, PathBuilder, Pixels, Window,
};
use quota_core::model::{CombinedDailyPoint, CurrencyMode};

use crate::format::{format_cny, format_money, format_money_compact, format_usd};
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::charts::math::{nice_ticks, paint_canvas_text, TextAlign};

const PAD_LEFT: f32 = 54.0;
const PAD_RIGHT: f32 = 16.0;
const PAD_TOP: f32 = 12.0;
const PAD_BOTTOM: f32 = 28.0;
pub(crate) const CHART_HEIGHT: f32 = 236.0;

#[allow(clippy::too_many_arguments)]
pub fn render_spending_trend_chart(
    days: &[CombinedDailyPoint],
    fx: f64,
    currency: CurrencyMode,
    agy_enabled: bool,
    cdx_enabled: bool,
    hovered_idx: Option<usize>,
    plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    palette: &ThemePalette,
    on_hover: impl Fn(Option<usize>, &mut Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    if days.is_empty() {
        return div()
            .w_full()
            .h(px(CHART_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.5))
            .text_color(palette.text_muted)
            .child("暂无每日消费记录")
            .into_any_element();
    }

    let values: Vec<(String, f64, f64)> = days
        .iter()
        .map(|d| {
            let agy = if agy_enabled { d.antigravity_usd } else { 0.0 };
            let cdx = if cdx_enabled { d.codex_usd } else { 0.0 };
            (d.date.clone(), agy, cdx)
        })
        .collect();
    let max_usd = values.iter().map(|(_, a, c)| a + c).fold(0.0_f64, f64::max);
    let (top_usd, ticks) = nice_ticks(max_usd.max(1.0), 4);

    let count = values.len();
    let bounds_paint = Rc::clone(&plot_bounds);
    let bounds_move = Rc::clone(&plot_bounds);
    let pal = *palette;
    let values = Rc::new(values);
    let values_paint = Rc::clone(&values);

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
            let plot_w = (w - PAD_LEFT - PAD_RIGHT).max(20.0);
            let plot_h = (h - PAD_TOP - PAD_BOTTOM).max(20.0);
            let bottom_y = plot_y + plot_h;

            // Grid lines + Y axis ticks
            for &tick in &ticks {
                let frac = (tick / top_usd).clamp(0.0, 1.0) as f32;
                let y = bottom_y - frac * plot_h;
                let mut dash = PathBuilder::stroke(px(1.0)).dash_array(&[px(3.0), px(3.0)]);
                dash.move_to(point(px(plot_x), px(y)));
                dash.line_to(point(px(plot_x + plot_w), px(y)));
                if let Ok(path) = dash.build() {
                    window.paint_path(path, pal.chart_grid);
                }
                let label = format_money_compact(tick, fx, currency);
                paint_canvas_text(
                    label,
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

            let col_w = plot_w / count as f32;
            let bar_w = (col_w * 0.56).clamp(4.0, 28.0);
            let label_stride = if count > 18 {
                4
            } else if count > 10 {
                2
            } else {
                1
            };

            for (idx, (date, agy, cdx)) in values_paint.iter().enumerate() {
                let cx_col = plot_x + (idx as f32 + 0.5) * col_w;
                let bar_left = cx_col - bar_w * 0.5;

                // Subtle column hover backdrop
                if hovered_idx == Some(idx) {
                    let hover_rect = Bounds {
                        origin: point(px(plot_x + idx as f32 * col_w), px(plot_y)),
                        size: size(px(col_w), px(plot_h)),
                    };
                    window.paint_quad(fill(hover_rect, pal.bg_surface_hover));
                }

                let agy_h = ((*agy / top_usd).clamp(0.0, 1.0) as f32) * plot_h;
                let cdx_h = ((*cdx / top_usd).clamp(0.0, 1.0) as f32) * plot_h;
                let top_cap = Corners {
                    top_left: px(4.0),
                    top_right: px(4.0),
                    bottom_left: px(0.0),
                    bottom_right: px(0.0),
                };

                if agy_h > 0.5 {
                    let rect = Bounds {
                        origin: point(px(bar_left), px(bottom_y - agy_h)),
                        size: size(px(bar_w), px(agy_h)),
                    };
                    let mut agy_bottom = pal.chart_bar_agy;
                    agy_bottom.a *= 0.80;
                    let bg = linear_gradient(
                        180.0,
                        linear_color_stop(pal.chart_bar_agy, 0.0),
                        linear_color_stop(agy_bottom, 1.0),
                    );
                    let mut quad = fill(rect, bg);
                    if cdx_h <= 0.5 {
                        quad = quad.corner_radii(top_cap);
                    }
                    window.paint_quad(quad);
                }
                if cdx_h > 0.5 {
                    let seam = if agy_h > 0.5 && cdx_h > 3.0 { 1.0 } else { 0.0 };
                    let rect = Bounds {
                        origin: point(px(bar_left), px(bottom_y - agy_h - cdx_h)),
                        size: size(px(bar_w), px((cdx_h - seam).max(1.0))),
                    };
                    let mut cdx_bottom = pal.chart_bar_cdx;
                    cdx_bottom.a *= 0.82;
                    let bg = linear_gradient(
                        180.0,
                        linear_color_stop(pal.chart_bar_cdx, 0.0),
                        linear_color_stop(cdx_bottom, 1.0),
                    );
                    window.paint_quad(fill(rect, bg).corner_radii(top_cap));
                }

                if idx % label_stride == 0 || idx + 1 == count {
                    let short = if date.len() >= 10 { &date[5..10] } else { date };
                    paint_canvas_text(
                        short.to_owned(),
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
        },
    )
    .w_full()
    .h(px(CHART_HEIGHT));

    let mut container = div()
        .id("spending-trend-chart")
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

    if let Some(idx) = hovered_idx
        && let Some((date, agy, cdx)) = values.get(idx)
    {
        let total = agy + cdx;
        let b = plot_bounds.get();
        let w: f32 = b.size.width.into();
        let plot_w = (w - PAD_LEFT - PAD_RIGHT).max(100.0);
        let col_x = PAD_LEFT + ((idx as f32 + 0.5) / count.max(1) as f32) * plot_w;
        let place_left = col_x > w * 0.58;

        let mut tip = div()
            .absolute()
            .top(px(10.0))
            .when(place_left, |el| el.right(px((w - col_x + 12.0).max(12.0))))
            .when(!place_left, |el| el.left(px((col_x + 12.0).max(PAD_LEFT))))
            .min_w(px(184.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette.chart_tooltip_border)
            .bg(palette.chart_tooltip_bg)
            .px(px(10.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .font_family(mono_font_family())
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(date.clone()),
            );

        if agy_enabled {
            tip = tip.child(tooltip_row(
                palette.chart_bar_agy,
                "Antigravity",
                format_money(Some(*agy), Some(agy * fx), currency),
                palette,
            ));
        }
        if cdx_enabled {
            tip = tip.child(tooltip_row(
                palette.chart_bar_cdx,
                "Codex",
                format_money(Some(*cdx), Some(cdx * fx), currency),
                palette,
            ));
        }
        tip = tip.child(
            div()
                .border_t_1()
                .border_color(palette.border_inner)
                .pt(px(4.0))
                .flex()
                .flex_row()
                .justify_between()
                .gap(px(10.0))
                .text_size(px(11.5))
                .child(div().text_color(palette.text_secondary).child("合计"))
                .child(
                    div()
                        .font_family(mono_font_family())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(match currency {
                            CurrencyMode::Both => {
                                format!(
                                    "{} ({})",
                                    format_usd(Some(total)),
                                    format_cny(Some(total * fx))
                                )
                            }
                            _ => format_money(Some(total), Some(total * fx), currency),
                        }),
                ),
        );

        container = container.child(tip);
    }

    container.into_any_element()
}

fn tooltip_row(
    dot: gpui::Hsla,
    label: &'static str,
    val: String,
    palette: &ThemePalette,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .text_size(px(11.5))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot))
                .child(div().text_color(palette.text_secondary).child(label)),
        )
        .child(
            div()
                .font_family(mono_font_family())
                .text_color(palette.text_primary)
                .child(val),
        )
}
