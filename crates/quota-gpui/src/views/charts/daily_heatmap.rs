use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, AnyElement, Bounds, FontWeight, MouseMoveEvent,
    Pixels, Window,
};
use quota_core::model::{CurrencyMode, DashboardViewModel, ProviderId, ProviderView};

use crate::format::{format_money, format_tokens, format_u64_commas};
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::charts::math::{build_heatmap_grid, paint_canvas_text, HeatmapCell, TextAlign};

const LEFT_LABEL_W: f32 = 24.0;
const TOP_MONTH_H: f32 = 18.0;
const CELL_GAP: f32 = 3.0;
const CHART_HEIGHT: f32 = 136.0;

pub struct HeatmapGrid {
    pub revision: u64,
    pub provider: ProviderId,
    columns: Vec<Vec<Option<HeatmapCell>>>,
    max_tokens: u64,
}

impl HeatmapGrid {
    pub fn new(vm: &DashboardViewModel, provider: &ProviderView) -> Self {
        let (columns, max_tokens) =
            build_heatmap_grid(&provider.daily, &vm.local_date, &vm.usage_history_from);
        Self {
            revision: vm.revision,
            provider: provider.provider,
            columns,
            max_tokens,
        }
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
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();

            let grid_x = ox + LEFT_LABEL_W;
            let grid_y = oy + TOP_MONTH_H;
            let avail_w = (w - LEFT_LABEL_W - 6.0).max(50.0);
            let avail_h = (h - TOP_MONTH_H - 6.0).max(50.0);

            let cell_by_w = (avail_w - CELL_GAP * (col_count as f32 - 1.0)) / col_count as f32;
            let cell_by_h = (avail_h - CELL_GAP * 6.0) / 7.0;
            let cell = cell_by_w.min(cell_by_h).clamp(6.0, 15.0);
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
                    let fill_color = if !cell_data.has_point || cell_data.total_tokens == 0 {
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
                    let mut quad = fill(rect, fill_color).corner_radii(px(2.5));
                    if hovered == Some((c_idx, r_idx)) {
                        quad = quad.border_widths(px(1.5)).border_color(pal.text_primary);
                    } else if cell_data.out_of_retention {
                        quad = quad.border_widths(px(0.8)).border_color(pal.border_subtle);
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
            let w: f32 = b.size.width.into();
            let h: f32 = b.size.height.into();
            let grid_x = ox + LEFT_LABEL_W;
            let grid_y = oy + TOP_MONTH_H;
            let avail_w = (w - LEFT_LABEL_W - 6.0).max(50.0);
            let avail_h = (h - TOP_MONTH_H - 6.0).max(50.0);
            let cell_by_w = (avail_w - CELL_GAP * (col_count as f32 - 1.0)) / col_count as f32;
            let cell_by_h = (avail_h - CELL_GAP * 6.0) / 7.0;
            let cell = cell_by_w.min(cell_by_h).clamp(6.0, 15.0);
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
        let place_left = (c as f32 / col_count as f32) > 0.55;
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
                .top(px(4.0))
                .when(place_left, |el| el.left(px(LEFT_LABEL_W + 8.0)))
                .when(!place_left, |el| el.right(px((w * 0.02).max(12.0))))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.chart_tooltip_border)
                .bg(palette.chart_tooltip_bg)
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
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

    // Bottom legend
    let legend = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(6.0))
        .text_size(px(10.5))
        .text_color(palette.text_muted)
        .child("少")
        .child(legend_box(palette.heatmap_empty))
        .child(legend_box(palette.heatmap_low))
        .child(legend_box(palette.heatmap_mid))
        .child(legend_box(palette.heatmap_high))
        .child("多");

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(container)
        .child(legend)
        .into_any_element()
}

fn legend_box(color: gpui::Hsla) -> gpui::Div {
    div().w(px(11.0)).h(px(11.0)).rounded(px(2.5)).bg(color)
}
