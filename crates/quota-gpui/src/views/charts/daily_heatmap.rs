use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, AnyElement, Bounds, FontWeight, MouseMoveEvent,
    Pixels, Window,
};
use quota_core::model::{CurrencyMode, DashboardViewModel, ProviderView};

use crate::format::{format_money, format_tokens, format_u64_commas};
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::charts::math::{
    build_heatmap_grid_days, paint_canvas_text, HeatmapCell, TextAlign,
};

const LEFT_LABEL_W: f32 = 24.0;
const TOP_MONTH_H: f32 = 18.0;
const CELL_GAP: f32 = 3.5;
const CHART_HEIGHT: f32 = 148.0;
const FOOTER_HEIGHT: f32 = 24.0;
const CELL_HEIGHT: f32 = (CHART_HEIGHT - TOP_MONTH_H - 6.0 - CELL_GAP * 6.0) / 7.0;

// Use the same square size for painting and hit testing when a full year
// needs to fit in a narrower viewport.
fn cell_side(width: Pixels, columns: usize) -> f32 {
    let available = f32::from(width) - LEFT_LABEL_W - 6.0;
    ((available + CELL_GAP) / columns as f32 - CELL_GAP).clamp(6.0, CELL_HEIGHT)
}

pub fn section_height(beside: bool) -> f32 {
    if beside {
        CHART_HEIGHT
    } else {
        CHART_HEIGHT + FOOTER_HEIGHT
    }
}

pub struct HeatmapGrid {
    columns: Vec<Vec<Option<HeatmapCell>>>,
    max_tokens: u64,
    active_days: usize,
}

impl HeatmapGrid {
    pub fn new_for_days(vm: &DashboardViewModel, provider: &ProviderView, days: i64) -> Self {
        let (columns, max_tokens) = build_heatmap_grid_days(
            &provider.daily,
            &vm.local_date,
            &vm.usage_history_from,
            days,
        );
        let active_days = columns
            .iter()
            .flatten()
            .flatten()
            .filter(|cell| cell.total_tokens > 0)
            .count();
        Self {
            columns,
            max_tokens,
            active_days,
        }
    }

    pub fn with_legend(
        &self,
        chart: AnyElement,
        range: &str,
        beside: bool,
        palette: &ThemePalette,
    ) -> AnyElement {
        let width =
            LEFT_LABEL_W + (CELL_HEIGHT + CELL_GAP) * self.columns.len() as f32 - CELL_GAP + 6.0;
        let peak = format_tokens(self.max_tokens, true);
        let legend = if beside {
            let metric = |label: String, value: String| {
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .justify_between()
                    .gap(px(14.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_secondary)
                            .child(label),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(value),
                    )
            };
            div()
                .w(px(228.0))
                .border_l_1()
                .border_color(palette.border_inner)
                .pl(px(24.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(metric(
                    format!("近 {range}活跃"),
                    format!("{} 天", self.active_days),
                ))
                .child(metric("单日峰值".into(), format!("{peak} Token")))
                .child(color_scale(palette))
        } else {
            div()
                .w(px(width))
                .max_w_full()
                .h(px(FOOTER_HEIGHT))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(11.0))
                .text_color(palette.text_secondary)
                .child(format!(
                    "近 {range}活跃 {} 天 · 单日峰值 {peak} Token",
                    self.active_days
                ))
                .child(color_scale(palette))
        };

        div()
            .w_full()
            .flex()
            .items_center()
            .when(beside, |row| row.flex_row().justify_center().gap(px(32.0)))
            .when(!beside, |row| row.flex_col())
            .child(div().w(px(width)).max_w_full().child(chart))
            .child(legend)
            .into_any_element()
    }
}

pub fn render_daily_heatmap_chart(
    grid: &Rc<HeatmapGrid>,
    currency: CurrencyMode,
    hovered: Option<(usize, usize)>,
    plot_bounds: Rc<Cell<Bounds<Pixels>>>,
    palette: &ThemePalette,
    on_hover: impl Fn(Option<(usize, usize)>, &mut Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let cols = &grid.columns;
    let max_tokens = grid.max_tokens;
    let col_count = cols.len().max(1);

    let bounds_paint = Rc::clone(&plot_bounds);
    let bounds_move = Rc::clone(&plot_bounds);
    let pal = *palette;
    let painted = Rc::clone(grid);
    let on_move_cb = on_hover.clone();
    let on_exit_cb = on_hover;

    let chart_canvas = canvas(
        move |bounds, _window, _cx| {
            bounds_paint.set(bounds);
        },
        move |bounds: Bounds<Pixels>, (), window, cx| {
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let grid_x = ox + LEFT_LABEL_W;
            let grid_y = oy + TOP_MONTH_H;
            let cell = cell_side(bounds.size.width, col_count);
            let step = cell + CELL_GAP;

            // Weekday labels on Mon(0), Wed(2), Fri(4), Sun(6)
            for (row, label) in [(0, "一"), (2, "三"), (4, "五"), (6, "日")] {
                let cy = grid_y + row as f32 * step + (cell - 10.0) * 0.5;
                paint_canvas_text(
                    label,
                    ox + 2.0,
                    cy,
                    9.5,
                    pal.chart_axis,
                    TextAlign::Left,
                    false,
                    window,
                    cx,
                );
            }

            let mut last_month = String::new();
            for (c_idx, col) in painted.columns.iter().enumerate() {
                let x = grid_x + c_idx as f32 * step;
                if let Some(first) = col.iter().flatten().next()
                    && first.date.len() >= 7
                {
                    let ym = &first.date[5..7];
                    if ym != last_month {
                        last_month = ym.to_owned();
                        let month_num: u32 = ym.parse().unwrap_or(0);
                        if month_num > 0 {
                            paint_canvas_text(
                                format!("{month_num}月"),
                                x,
                                oy + 2.0,
                                9.5,
                                pal.chart_axis,
                                TextAlign::Left,
                                false,
                                window,
                                cx,
                            );
                        }
                    }
                }

                for (r_idx, slot) in col.iter().enumerate() {
                    let Some(cell_data) = slot else { continue };
                    let y = grid_y + r_idx as f32 * step;
                    let fill_color = if cell_data.out_of_retention {
                        let mut faint = pal.heatmap_empty;
                        faint.a *= 0.42;
                        faint
                    } else if !cell_data.has_point || cell_data.total_tokens == 0 {
                        pal.heatmap_empty
                    } else if max_tokens == 0 {
                        pal.heatmap_low
                    } else {
                        let ratio = cell_data.total_tokens as f64 / max_tokens as f64;
                        if ratio <= 0.25 {
                            pal.heatmap_low
                        } else if ratio <= 0.62 {
                            pal.heatmap_mid
                        } else {
                            pal.heatmap_high
                        }
                    };
                    let rect = Bounds {
                        origin: point(px(x), px(y)),
                        size: size(px(cell), px(cell)),
                    };
                    let mut quad = fill(rect, fill_color).corner_radii(px(3.0));
                    if hovered == Some((c_idx, r_idx)) {
                        quad = quad.border_widths(px(1.5)).border_color(pal.text_primary);
                    }
                    window.paint_quad(quad);
                }
            }
        },
    )
    .w_full()
    .h(px(CHART_HEIGHT));

    let mut container = div()
        .id("daily-heatmap-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT))
        .on_mouse_move(move |ev: &MouseMoveEvent, window, cx| {
            let b = bounds_move.get();
            let ox: f32 = b.origin.x.into();
            let oy: f32 = b.origin.y.into();
            let grid_x = ox + LEFT_LABEL_W;
            let grid_y = oy + TOP_MONTH_H;
            let cell = cell_side(b.size.width, col_count);
            let step = cell + CELL_GAP;

            let mx: f32 = ev.position.x.into();
            let my: f32 = ev.position.y.into();
            let next = if mx >= grid_x && my >= grid_y {
                let c = ((mx - grid_x) / step).floor() as usize;
                let r = ((my - grid_y) / step).floor() as usize;
                if c < col_count && r < 7 {
                    Some((c, r))
                } else {
                    None
                }
            } else {
                None
            };
            on_move_cb(next, window, cx);
        })
        .on_hover(move |is_hovered, window, cx| {
            if !is_hovered {
                on_exit_cb(None, window, cx);
            }
        })
        .child(chart_canvas);

    if let Some((c, r)) = hovered
        && let Some(Some(cell_data)) = cols.get(c).and_then(|col| col.get(r))
    {
        let b = plot_bounds.get();
        let w: f32 = b.size.width.into();
        let small = w < 430.0;
        let place_left = c * 2 > col_count;
        let desc = if cell_data.has_point {
            format!(
                "{} · {} · {} 次",
                format_tokens(cell_data.total_tokens, true),
                format_money(Some(cell_data.cost_usd), Some(cell_data.cost_cny), currency),
                format_u64_commas(cell_data.requests)
            )
        } else if cell_data.out_of_retention {
            "超出配置留存范围".to_owned()
        } else {
            "无用量记录".to_owned()
        };

        container = container.child(
            div()
                .absolute()
                .when(r < 3, |el| el.bottom(px(4.0)))
                .when(r >= 3, |el| el.top(px(4.0)))
                .when(place_left, |el| el.left(px(6.0)))
                .when(!place_left, |el| el.right(px(6.0)))
                .max_w(px((w - 12.0).max(0.0)))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.chart_tooltip_border)
                .bg(palette.chart_tooltip_bg)
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .when(small, |el| el.flex_col().gap(px(2.0)))
                .when(!small, |el| el.flex_row().items_center().gap(px(8.0)))
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(cell_data.date.clone()),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .text_color(palette.text_secondary)
                        .child(desc),
                ),
        );
    }

    container.into_any_element()
}

fn color_scale(palette: &ThemePalette) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(10.5))
        .text_color(palette.text_muted)
        .child("少")
        .child(legend_box(palette.heatmap_empty))
        .child(legend_box(palette.heatmap_low))
        .child(legend_box(palette.heatmap_mid))
        .child(legend_box(palette.heatmap_high))
        .child("多")
}

fn legend_box(color: gpui::Hsla) -> gpui::Div {
    div().w(px(11.0)).h(px(11.0)).rounded(px(2.5)).bg(color)
}
