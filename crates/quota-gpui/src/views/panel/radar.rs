use quota_core::watcher::PublishedSnapshots;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use gpui::{
    div, img, prelude::*, px, relative, AnyElement, Context, FontWeight, ObjectFit, SharedString,
};
use quota_core::model::{
    CurrencyMode, FreshnessState, ProviderId, ProviderView, ServiceTier, WeeklyCyclePoint,
};

use crate::assets::embedded_image;
use crate::format::{
    anti_nerf_label, format_cycle_range, format_money, format_money_compact, format_rate_per_m,
    format_signed_pct, format_signed_pp, format_tokens, format_tps, format_u64_commas,
    throttle_label, tier_label,
};
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::charts::daily_heatmap::{render_daily_heatmap_chart, HeatmapGrid};
use crate::views::charts::tps_timeline::render_tps_timeline_chart;
use crate::views::charts::weekly_capacity::{cycle_unit_price_per_m, render_weekly_capacity_chart};
use crate::views::charts::{daily_heatmap, tps_timeline, weekly_capacity};
use crate::views::components::quota_card::{provider_logo_path, render_money_inline};
use crate::views::components::select::{
    render_select, render_tier_select, SelectLayout, SelectOption,
};
use crate::views::panel::{CapacityRightMetric, HeatmapRange, MainPanelView};

// Each plot owns its hover state. Moving across one chart does not invalidate
// the other canvases. Keep only a weak reference to the published frame.
#[derive(Default)]
pub(super) struct RadarPlots {
    capacity: Option<gpui::Entity<RadarPlot>>,
    tps: Option<gpui::Entity<RadarPlot>>,
    heatmap: Option<gpui::Entity<RadarPlot>>,
}

#[derive(Clone, Copy, PartialEq)]
enum PlotKind {
    Capacity(CapacityRightMetric),
    Tps(Option<usize>),
    Heatmap { range: HeatmapRange, beside: bool },
}

struct RadarPlot {
    snapshot: Weak<PublishedSnapshots>,
    provider: usize,
    currency: CurrencyMode,
    palette: ThemePalette,
    kind: PlotKind,
    bounds: Rc<Cell<gpui::Bounds<gpui::Pixels>>>,
    hovered: Option<usize>,
    cell: Option<(usize, usize)>,
    grid: Option<Rc<HeatmapGrid>>,
}

impl RadarPlot {
    fn cached(
        slot: &mut Option<gpui::Entity<Self>>,
        snapshot: &Arc<PublishedSnapshots>,
        provider: usize,
        currency: CurrencyMode,
        palette: &ThemePalette,
        kind: PlotKind,
        cx: &mut Context<MainPanelView>,
    ) -> gpui::AnyView {
        let snapshot = Arc::downgrade(snapshot);
        if let Some(entity) = slot.as_ref() {
            let plot = entity.read(cx);
            if !plot.snapshot.ptr_eq(&snapshot)
                || plot.provider != provider
                || plot.kind != kind
                || plot.currency != currency
                || plot.palette.is_light != palette.is_light
            {
                *slot = None;
            }
        }
        let entity = slot.get_or_insert_with(|| {
            cx.new(|_| Self {
                snapshot,
                provider,
                currency,
                palette: *palette,
                kind,
                bounds: Rc::default(),
                hovered: None,
                cell: None,
                grid: None,
            })
        });
        let height = match kind {
            PlotKind::Capacity(_) => weekly_capacity::CHART_HEIGHT,
            PlotKind::Tps(_) => tps_timeline::CHART_HEIGHT,
            PlotKind::Heatmap { beside, .. } => daily_heatmap::section_height(beside),
        };
        gpui::AnyView::from(entity.clone()).cached(
            gpui::StyleRefinement::default()
                .w_full()
                .h(px(height))
                .flex_shrink_0(),
        )
    }
}

impl gpui::Render for RadarPlot {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(snapshot) = self.snapshot.upgrade() else {
            return div().into_any_element();
        };
        let vm = &snapshot.dashboard;
        let provider = &vm.providers[self.provider];
        let entity = cx.entity().downgrade();
        let hover = move |idx, _: &mut gpui::Window, cx: &mut gpui::App| {
            let _ = entity.update(cx, |this, cx| {
                if this.hovered != idx {
                    this.hovered = idx;
                    cx.notify();
                }
            });
        };
        match self.kind {
            PlotKind::Capacity(metric) => {
                let radar = &provider.anti_nerf;
                render_weekly_capacity_chart(
                    provider.provider,
                    &radar.history_weeks,
                    radar.baseline_4w_usd,
                    vm.usd_to_cny,
                    self.currency,
                    metric,
                    self.hovered,
                    self.bounds.clone(),
                    &self.palette,
                    hover,
                )
            }
            PlotKind::Tps(index) => {
                let tps = index
                    .and_then(|i| provider.tps_by_model_tier.get(i))
                    .unwrap_or(&provider.anti_throttle);
                render_tps_timeline_chart(
                    &tps.history_7d_samples,
                    tps.baseline_7d_p50_tps,
                    tps.baseline_7d_p90_tps,
                    self.hovered,
                    self.bounds.clone(),
                    &self.palette,
                    hover,
                )
            }
            PlotKind::Heatmap { range, beside } => {
                let grid = self.grid.get_or_insert_with(|| {
                    Rc::new(HeatmapGrid::new_for_days(vm, provider, range.days()))
                });
                let entity = cx.entity().downgrade();
                let chart = render_daily_heatmap_chart(
                    grid,
                    self.currency,
                    self.cell,
                    self.bounds.clone(),
                    &self.palette,
                    move |cell, _, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            if this.cell != cell {
                                this.cell = cell;
                                cx.notify();
                            }
                        });
                    },
                );
                grid.with_legend(chart, range.label(), beside, &self.palette)
            }
        }
    }
}

pub fn render_radar_tab(
    view: &mut MainPanelView,
    snapshot: &Arc<PublishedSnapshots>,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> AnyElement {
    let vm = &snapshot.dashboard;
    let Some((index, provider)) = vm
        .providers
        .iter()
        .enumerate()
        .filter(|(_, provider)| provider.enabled)
        .min_by_key(|(_, provider)| provider.provider != view.radar_provider)
    else {
        return div()
            .w_full()
            .rounded(px(14.0))
            .border_1()
            .border_color(palette.border_subtle)
            .bg(palette.bg_card)
            .p(px(28.0))
            .text_size(px(13.0))
            .text_color(palette.text_secondary)
            .child("当前未启用任何监控平台，请在「价格表与设置」中开启至少一个平台。")
            .into_any_element();
    };
    let enabled: Vec<_> = vm.providers.iter().filter(|p| p.enabled).collect();
    let switcher =
        render_provider_switcher(&enabled, provider.provider, palette, cx, |this, pid| {
            this.radar_provider = pid;
            this.cycle_list.reset(0);
            this.expanded_cycle_key = None;
            this.tps_model_id = None;
            this.tps_tier = None;
        });

    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(switcher)
        .child(render_weekly_capacity_section(
            view, snapshot, index, currency, palette, cx,
        ))
        .child(render_tps_timeline_section(
            view, snapshot, index, currency, palette, cx,
        ))
        .child(render_heatmap_section(
            view, snapshot, index, currency, palette, cx,
        ))
        .child(render_weekly_bill_section(
            Arc::clone(snapshot),
            index,
            currency,
            palette,
        ))
        .into_any_element()
}

pub fn render_provider_switcher(
    enabled: &[&ProviderView],
    active: ProviderId,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
    on_pick: fn(&mut MainPanelView, ProviderId),
) -> gpui::Div {
    let pal = *palette;
    let mut row = div().flex().flex_row().items_center().gap(px(8.0));
    for p in enabled {
        let pid = p.provider;
        let is_active = pid == active;
        let (soft, border, text_c, soft_hover) = match pid {
            ProviderId::Antigravity => (
                pal.brand_agy_soft,
                pal.brand_agy_border,
                pal.brand_agy_text,
                pal.brand_agy_soft_hover,
            ),
            ProviderId::Codex => (
                pal.brand_cdx_soft,
                pal.brand_cdx_border,
                pal.brand_cdx_text,
                pal.brand_cdx_soft_hover,
            ),
        };
        row = row.child(
            div()
                .id(SharedString::from(format!("provider-pill-{pid:?}")))
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(if is_active {
                    border
                } else {
                    palette.border_subtle
                })
                .bg(if is_active { soft } else { palette.bg_card })
                .cursor_pointer()
                .hover(move |s| {
                    if is_active {
                        s.bg(soft_hover)
                    } else {
                        s.bg(pal.bg_surface_hover).border_color(pal.border_strong)
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    on_pick(this, pid);
                    this.open_select = None;
                    cx.notify();
                }))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .child(
                    img(embedded_image(provider_logo_path(pid)))
                        .size(px(16.0))
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_active {
                            text_c
                        } else {
                            palette.text_primary
                        })
                        .child(p.display_name.clone()),
                ),
        );
    }
    row
}

fn render_weekly_capacity_section(
    view: &mut MainPanelView,
    snapshot: &Arc<PublishedSnapshots>,
    provider_index: usize,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let provider = &snapshot.dashboard.providers[provider_index];
    let fx = snapshot.dashboard.usd_to_cny;
    let radar = &provider.anti_nerf;
    let (status_bg, status_border, status_fg) = palette.anti_nerf_colors(radar.status);
    let current_cycle = radar.history_weeks.iter().find(|w| w.is_current);
    let used_pct = provider
        .weekly_quota
        .as_ref()
        .filter(|quota| quota.freshness != FreshnessState::Expired)
        .and_then(|quota| quota.used_percent)
        .or_else(|| current_cycle.map(|c| c.max_used_percent));
    let used_tokens = current_cycle
        .map(|c| c.used_total_tokens.unwrap_or(c.used_input_tokens))
        .unwrap_or(provider.capacity.used_input_tokens);
    let current_unit_price = current_cycle.and_then(cycle_unit_price_per_m);
    let inferred_full_tok = current_cycle
        .and_then(|c| {
            c.inferred_full_week_total_tokens
                .or(c.inferred_full_week_input_tokens)
        })
        .or(provider.capacity.inferred_full_week_input_tokens);
    let top_model_sub = current_cycle
        .and_then(|c| c.models.first())
        .map(|m| format!("主模型 {} ({:.0}%)", m.display_name, m.cost_share_pct))
        .unwrap_or_else(|| "按官方周额度反推".to_owned());

    // Wrap the cards in pairs so a narrow panel has two balanced rows.
    let pair = || div().flex_1().min_w(px(460.0)).flex().gap(px(10.0));
    let cost_cards = pair()
        .child(mini_kpi(
            "当前周期已用额度",
            used_pct
                .map(|p| format!("{p:.1}%"))
                .unwrap_or_else(|| "—".to_owned()),
            format!(
                "等价估值 {}",
                format_money(
                    Some(radar.used_cycle_usd),
                    Some(radar.used_cycle_cny),
                    currency
                )
            ),
            palette.text_primary,
            palette,
        ))
        .child(mini_kpi(
            "反推 100% 周估值",
            format_money(
                radar.inferred_full_week_usd,
                radar.inferred_full_week_cny,
                currency,
            ),
            match (radar.baseline_4w_usd, radar.delta_vs_baseline_pct) {
                (Some(b), Some(d)) => format!(
                    "同套餐近{}周基线 {} ({})",
                    radar.baseline_sample_count.max(1),
                    format_money(Some(b), radar.baseline_4w_cny, currency),
                    format_signed_pct(Some(d))
                ),
                (Some(b), None) => format!(
                    "同套餐近{}周基线 {}",
                    radar.baseline_sample_count,
                    format_money(Some(b), radar.baseline_4w_cny, currency)
                ),
                _ => "同套餐基线建档中".to_owned(),
            },
            palette.text_info,
            palette,
        ));
    let token_cards = pair()
        .child(mini_kpi(
            "当前周期已用 Token",
            format_tokens(used_tokens, true),
            format!(
                "均价 {}/M · 缓存 {:.1}% ({})",
                current_unit_price
                    .map(format_rate_per_m)
                    .unwrap_or_else(|| "—".into()),
                provider.capacity.cache_hit_rate_pct,
                format_signed_pp(radar.cache_hit_delta_pct)
            ),
            palette.text_primary,
            palette,
        ))
        .child(mini_kpi(
            "反推满周总 / 输入 Token",
            inferred_full_tok
                .map(|t| format_tokens(t, true))
                .unwrap_or_else(|| "—".to_owned()),
            top_model_sub,
            palette.text_good,
            palette,
        ));
    let kpis = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(10.0))
        .child(cost_cards)
        .child(token_cards);

    // Right axis toggle
    let metric = view.capacity_right_metric;
    let chart = RadarPlot::cached(
        &mut view.radar_plots.capacity,
        snapshot,
        provider_index,
        currency,
        palette,
        PlotKind::Capacity(metric),
        cx,
    );

    let metric_btn = |target: CapacityRightMetric, label: &'static str, id: &'static str| {
        let on = metric == target;
        div()
            .id(id)
            .px(px(9.0))
            .py(px(3.5))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if on {
                pal.brand_agy_soft
            } else {
                gpui::transparent_black()
            })
            .text_size(px(11.0))
            .font_weight(if on {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(if on {
                pal.brand_agy_text
            } else {
                pal.text_secondary
            })
            .hover(move |s| {
                if on {
                    s.bg(pal.brand_agy_soft_hover)
                } else {
                    s.bg(pal.bg_surface_hover).text_color(pal.text_primary)
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.capacity_right_metric = target;
                cx.notify();
            }))
            .child(label)
    };

    // Legend bar
    let bar_dot = match provider.provider {
        ProviderId::Antigravity => palette.chart_bar_agy,
        ProviderId::Codex => palette.chart_bar_cdx,
    };
    let mut chart_legend = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(14.0))
        .gap_y(px(4.0))
        .text_size(px(11.0))
        .text_color(palette.text_secondary)
        .child(legend_item(bar_dot, "反推 100% 周估值（左轴）"))
        .child(legend_item(palette.spark_warn, "缓存命中率 (0–100%)"))
        .child(legend_item(
            palette.chart_line_tokens,
            match metric {
                CapacityRightMetric::Tokens => "反推满周 Token（右轴）",
                CapacityRightMetric::UnitPrice => "综合均价 $/M（右轴）",
            },
        ));
    if let Some(base) = radar.baseline_4w_usd.filter(|v| v.is_finite() && *v > 0.0) {
        // Use a dashed sample to distinguish this reference from the green Codex bars.
        let sample = div()
            .flex()
            .gap(px(2.0))
            .children((0..3).map(|_| div().w(px(5.0)).h(px(1.5)).bg(palette.text_good)));
        chart_legend = chart_legend.child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_color(palette.text_good)
                .child(sample)
                .child(format!(
                    "近{}周基线 {}",
                    radar.baseline_sample_count.max(1),
                    format_money_compact(base, fx, currency)
                )),
        );
    }

    // Keep the virtual list in a definite-width column, including below 920px.
    let mut table = div()
        .flex_shrink_0()
        .w_full()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette.border_inner)
        .overflow_hidden()
        .flex()
        .flex_col();

    table = table.child(
        div()
            .w_full()
            .bg(palette.bg_surface)
            .px(px(10.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(palette.border_inner)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(cycle_period_column().child("周期 / 套餐 / 主模型"))
            .child(cycle_usage_column().child("已用额度"))
            .child(div().flex_1().text_right().child("等价估值"))
            .child(div().flex_1().text_right().child("满周估值"))
            .child(div().flex_1().text_right().child("Token / 均价"))
            .child(div().w(px(68.0)).text_right().child("满周 Token"))
            .child(div().w(px(48.0)).text_right().child("缓存率")),
    );

    if radar.history_weeks.is_empty() {
        table = table.child(
            div()
                .p(px(16.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child("暂无归档周周期记录"),
        );
    } else {
        let count = radar.history_weeks.len();
        if view.cycle_list.item_count() != count {
            view.cycle_list.reset(count);
        }
        let snapshot = Arc::clone(snapshot);
        let list = gpui::list(
            view.cycle_list.clone(),
            cx.processor(move |this, index: usize, _, cx| {
                let radar = &snapshot.dashboard.providers[provider_index].anti_nerf;
                let pt = &radar.history_weeks[count - index - 1];
                this.render_cycle_row(
                    pt,
                    index,
                    radar.baseline_4w_usd.filter(|_| pt.is_current_plan),
                    bar_dot,
                    fx,
                    currency,
                    &pal,
                    cx,
                )
            }),
        )
        .w_full()
        .h(px(if count > 5 || view.expanded_cycle_key.is_some() {
            380.0
        } else {
            count as f32 * 72.0
        }))
        .flex_shrink_0();
        table = table.child(list);
    }

    div()
        .w_full()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .shadow(palette.card_shadow())
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        // Header
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child("防降额雷达 & 历史周周期"),
                                )
                                .child(
                                    div()
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(status_border)
                                        .bg(status_bg)
                                        .px(px(7.0))
                                        .py(px(1.5))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(status_fg)
                                        .child(anti_nerf_label(radar.status)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "{} · 按官方周额度周期永久归档 · 共 {} 个周期",
                                    radar.note,
                                    radar.history_weeks.len()
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .p(px(2.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .child(metric_btn(
                            CapacityRightMetric::Tokens,
                            "满周 Token",
                            "cap-metric-tokens",
                        ))
                        .child(metric_btn(
                            CapacityRightMetric::UnitPrice,
                            "综合均价 /M",
                            "cap-metric-price",
                        )),
                ),
        )
        .child(kpis)
        .child(chart_legend)
        .child(chart)
        .child(table)
}

fn cycle_period_column() -> gpui::Div {
    div()
        .w(relative(0.23))
        .min_w(px(154.0))
        .max_w(px(210.0))
        .flex_shrink_0()
}

fn cycle_usage_column() -> gpui::Div {
    div()
        .w(relative(0.14))
        .min_w(px(102.0))
        .max_w(px(130.0))
        .flex_shrink_0()
}

fn cycle_amount(
    usd: Option<f64>,
    fx: f64,
    currency: CurrencyMode,
    color: gpui::Hsla,
    weight: FontWeight,
) -> gpui::Div {
    if usd.is_none() {
        return div().text_right().text_color(color).child("—");
    }
    render_money_inline(
        usd,
        usd.map(|amount| amount * fx),
        currency,
        px(11.5),
        px(11.0),
        weight,
        color,
        color,
    )
    .w_full()
    .flex_wrap()
    .justify_end()
    .gap_y(px(0.0))
    .whitespace_nowrap()
}

impl MainPanelView {
    #[allow(clippy::too_many_arguments)]
    fn render_cycle_row(
        &self,
        pt: &WeeklyCyclePoint,
        rev_idx: usize,
        baseline: Option<f64>,
        bar_dot: gpui::Hsla,
        fx: f64,
        currency: CurrencyMode,
        palette: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = *palette;
        let cycle_key = format!(
            "{}-{}",
            pt.cycle_start_ms,
            pt.plan_tier.as_deref().unwrap_or_default()
        );
        let is_expanded = self.expanded_cycle_key.as_deref() == Some(cycle_key.as_str());
        let key_click = cycle_key.clone();
        let used_tok = pt.used_total_tokens.unwrap_or(pt.used_input_tokens);
        let full_tok = pt
            .inferred_full_week_total_tokens
            .or(pt.inferred_full_week_input_tokens);
        let unit_p = cycle_unit_price_per_m(pt);
        let delta_vs_base = match (pt.inferred_full_week_usd, baseline) {
            (Some(v), Some(b)) if b > 0.0 && pt.max_used_percent >= 10.0 => {
                Some(((v - b) / b) * 100.0)
            }
            _ => None,
        };
        let primary_model = pt
            .models
            .first()
            .map(|m| format!("{} ({:.0}%)", m.display_name, m.cost_share_pct))
            .unwrap_or_else(|| "—".to_owned());

        let mut badges = div().flex().flex_row().items_center().gap(px(4.0));
        if let Some(plan) = &pt.plan_tier {
            badges = badges.child(tiny_tag(
                plan.to_ascii_uppercase(),
                palette.bg_surface,
                palette.text_secondary,
            ));
        }
        if pt.is_current {
            badges = badges.child(tiny_tag(
                "进行中",
                palette.brand_agy_soft,
                palette.brand_agy_text,
            ));
        }
        if pt.window_mode == "rolling" {
            badges = badges.child(tiny_tag("滚动", palette.bg_surface, palette.text_secondary));
        }
        let dur_ms = pt.cycle_end_ms - pt.cycle_start_ms;
        if !pt.is_current && dur_ms > 0 && dur_ms < 6 * 86_400_000 {
            badges = badges.child(tiny_tag(
                "提前重置",
                palette.warn_soft_bg,
                palette.text_warn,
            ));
        }

        let bar_frac = (pt.max_used_percent / 100.0).clamp(0.0, 1.0) as f32;

        let row = div()
            .id(SharedString::from(format!("cycle-row-{rev_idx}")))
            .w_full()
            .px(px(10.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(palette.border_inner)
            .bg(if is_expanded {
                palette.bg_surface
            } else {
                gpui::transparent_black()
            })
            .cursor_pointer()
            .hover(move |s| s.bg(pal.bg_surface_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.expanded_cycle_key.as_deref() == Some(key_click.as_str()) {
                    this.expanded_cycle_key = None;
                } else {
                    this.expanded_cycle_key = Some(key_click.clone());
                }
                let list = &this.cycle_list;
                let top = list.logical_scroll_top();
                list.reset(list.item_count());
                list.scroll_to(top);
                cx.notify();
            }))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            // Col 1: Range & primary model
            .child(
                cycle_period_column()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "{} {}",
                                        if is_expanded { "▾" } else { "▸" },
                                        pt.label
                                    )),
                            )
                            .child(badges),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(palette.text_muted)
                            .child(primary_model),
                    ),
            )
            // Col 2: Used % bar + requests
            .child(
                cycle_usage_column()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .child(
                                div()
                                    .text_color(palette.text_primary)
                                    .child(format!("{:.1}%", pt.max_used_percent)),
                            )
                            .child(
                                div().text_color(palette.text_muted).child(
                                    pt.requests
                                        .map(|r| format!("{}次", format_u64_commas(r)))
                                        .unwrap_or_default(),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .h(px(4.5))
                            .w_full()
                            .rounded_full()
                            .bg(palette.bg_track)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(bar_frac))
                                    .rounded_full()
                                    .bg(bar_dot),
                            ),
                    ),
            )
            // Col 3: Used cost
            .child(div().flex_1().min_w_0().child(cycle_amount(
                Some(pt.used_cost_usd),
                fx,
                currency,
                palette.text_primary,
                FontWeight::NORMAL,
            )))
            // Col 4: Inferred 100% + delta
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_end()
                    .text_right()
                    .font_family(mono_font_family())
                    .child(cycle_amount(
                        pt.inferred_full_week_usd,
                        fx,
                        currency,
                        palette.text_info,
                        FontWeight::MEDIUM,
                    ))
                    .when_some(delta_vs_base, |el, d| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(if d <= -15.0 {
                                    palette.text_danger
                                } else if d >= 15.0 {
                                    palette.text_good
                                } else {
                                    palette.text_muted
                                })
                                .child(format_signed_pct(Some(d))),
                        )
                    }),
            )
            // Col 5: Used tokens / unit price
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_end()
                    .font_family(mono_font_family())
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_primary)
                            .child(format_tokens(used_tok, true)),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(palette.text_muted)
                            .child(
                                unit_p
                                    .map(|u| format!("{}/M", format_rate_per_m(u)))
                                    .unwrap_or_else(|| "—".into()),
                            ),
                    ),
            )
            // Col 6: Inferred full tokens
            .child(
                div()
                    .w(px(68.0))
                    .font_family(mono_font_family())
                    .text_size(px(11.5))
                    .text_right()
                    .text_color(palette.text_secondary)
                    .child(
                        full_tok
                            .map(|t| format_tokens(t, true))
                            .unwrap_or_else(|| "—".into()),
                    ),
            )
            // Col 7: Cache hit %
            .child(
                div()
                    .w(px(48.0))
                    .font_family(mono_font_family())
                    .text_size(px(11.5))
                    .text_right()
                    .text_color(palette.text_warn)
                    .child(format!("{:.1}%", pt.cache_hit_rate_pct)),
            );
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(row)
            .when(is_expanded, |el| {
                el.child(render_cycle_detail_drawer(pt, fx, currency, palette))
            })
            .into_any_element()
    }
}

fn render_cycle_detail_drawer(
    pt: &WeeklyCyclePoint,
    fx: f64,
    currency: CurrencyMode,
    palette: &ThemePalette,
) -> gpui::Div {
    let mut drawer = div()
        .w_full()
        .bg(palette.bg_elevated)
        .border_b_1()
        .border_color(palette.border_inner)
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(11.5))
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_color(palette.text_primary)
                        .child(format!(
                            "周期完整区间：{}",
                            format_cycle_range(pt.cycle_start_ms, pt.cycle_end_ms)
                        )),
                )
                .child(
                    div().text_color(palette.text_muted).child(
                        pt.plan_tier
                            .clone()
                            .unwrap_or_default()
                            .to_ascii_uppercase(),
                    ),
                ),
        );

    // 5-bucket atomic token breakdown
    if pt.used_total_tokens.is_some() {
        let buckets = [
            ("未缓存输入", pt.used_uncached_input_tokens.unwrap_or(0)),
            ("缓存读", pt.used_cache_read_tokens.unwrap_or(0)),
            ("缓存写", pt.used_cache_write_tokens.unwrap_or(0)),
            ("总输出", pt.used_output_tokens.unwrap_or(0)),
            ("其中推理", pt.used_reasoning_tokens.unwrap_or(0)),
        ];
        let mut row = div().w_full().flex().flex_row().gap(px(8.0));
        for (label, count) in buckets {
            row = row.child(
                div()
                    .flex_1()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette.border_inner)
                    .bg(palette.bg_surface)
                    .px(px(9.0))
                    .py(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(palette.text_muted)
                            .child(label),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(format_tokens(count, true)),
                    ),
            );
        }
        drawer = drawer.child(row);
    } else {
        drawer = drawer.child(
            div()
                .text_size(px(11.0))
                .text_color(palette.text_muted)
                .child(format!(
                    "旧版归档周期仅保留总输入 Token：{}",
                    format_tokens(pt.used_input_tokens, true)
                )),
        );
    }

    // Per-cycle model share sub-table
    if !pt.models.is_empty() {
        let mut mtable = div()
            .w_full()
            .rounded(px(8.0))
            .border_1()
            .border_color(palette.border_inner)
            .overflow_hidden()
            .flex()
            .flex_col();

        mtable = mtable.child(
            div()
                .w_full()
                .bg(palette.bg_surface)
                .px(px(10.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(palette.border_inner)
                .flex()
                .flex_row()
                .gap(px(8.0))
                .text_size(px(10.5))
                .text_color(palette.text_secondary)
                .child(div().w(px(150.0)).child("模型"))
                .child(div().w(px(84.0)).child("费用占比"))
                .child(div().w(px(52.0)).text_right().child("请求"))
                .child(div().flex_1().text_right().child("Token (占比)"))
                .child(div().flex_1().text_right().child("等效估值"))
                .child(div().w(px(76.0)).text_right().child("均价")),
        );

        for m in &pt.models {
            let unit = if m.total_tokens > 0 {
                Some(m.cost_usd / (m.total_tokens as f64 / 1_000_000.0))
            } else {
                None
            };
            mtable = mtable.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(palette.border_inner)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.5))
                    .child(
                        div()
                            .w(px(150.0))
                            .text_color(palette.text_primary)
                            .child(format!(
                                "{} · {}",
                                m.display_name,
                                tier_label(m.service_tier)
                            )),
                    )
                    .child(
                        div()
                            .w(px(84.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(4.5))
                                    .rounded_full()
                                    .bg(palette.bg_track)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(
                                                (m.cost_share_pct / 100.0).clamp(0.0, 1.0) as f32
                                            ))
                                            .rounded_full()
                                            .bg(palette.brand_agy),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(42.0))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .text_color(palette.text_secondary)
                                    .child(format!("{:.1}%", m.cost_share_pct)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(52.0))
                            .text_right()
                            .font_family(mono_font_family())
                            .text_color(palette.text_secondary)
                            .child(format_u64_commas(m.requests)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_right()
                            .font_family(mono_font_family())
                            .text_color(palette.text_primary)
                            .child(format!(
                                "{} ({:.1}%)",
                                format_tokens(m.total_tokens, true),
                                m.token_share_pct
                            )),
                    )
                    .child(div().flex_1().min_w_0().child(cycle_amount(
                        Some(m.cost_usd),
                        fx,
                        currency,
                        palette.text_primary,
                        FontWeight::NORMAL,
                    )))
                    .child(
                        div()
                            .w(px(76.0))
                            .text_right()
                            .font_family(mono_font_family())
                            .text_color(palette.text_muted)
                            .child(
                                unit.map(|u| format!("{}/M", format_rate_per_m(u)))
                                    .unwrap_or_else(|| "—".into()),
                            ),
                    ),
            );
        }
        drawer = drawer.child(mtable);
    }

    drawer
}

fn render_tps_timeline_section(
    view: &mut MainPanelView,
    snapshot: &Arc<PublishedSnapshots>,
    index: usize,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let provider = &snapshot.dashboard.providers[index];
    let entries = &provider.tps_by_model_tier;
    let mut model_ids: Vec<String> = Vec::new();
    for e in entries {
        if !e.primary_model.is_empty() && !model_ids.contains(&e.primary_model) {
            model_ids.push(e.primary_model.clone());
        }
    }
    let selected_model = view
        .tps_model_id
        .as_deref()
        .filter(|id| model_ids.iter().any(|m| m == id))
        .or_else(|| model_ids.first().map(String::as_str))
        .unwrap_or(provider.anti_throttle.primary_model.as_str())
        .to_owned();

    let mut tiers: Vec<ServiceTier> = entries
        .iter()
        .filter(|e| e.primary_model == selected_model)
        .map(|e| e.service_tier)
        .collect();
    tiers.dedup();
    let selected_tier = view
        .tps_tier
        .filter(|t| tiers.contains(t))
        .or_else(|| tiers.first().copied())
        .unwrap_or(provider.anti_throttle.service_tier);

    let selected = entries
        .iter()
        .position(|e| e.primary_model == selected_model && e.service_tier == selected_tier);
    let active_tps = selected
        .map(|i| &entries[i])
        .unwrap_or(&provider.anti_throttle);

    let (tps_bg, tps_border, tps_fg) = palette.throttle_colors(active_tps.status, false);

    let model_options: Vec<SelectOption> = model_ids
        .iter()
        .map(|id| SelectOption::new(id.clone(), id.clone()))
        .collect();
    let entity_model = cx.entity().downgrade();
    let entity_tier = cx.entity().downgrade();

    let mut controls = div().flex().flex_shrink_0().items_center().gap(px(8.0));
    if !model_options.is_empty() {
        let is_open = view.is_select_open("tps-model");
        controls = controls.child(render_select(
            "tps-model",
            &selected_model,
            &model_options,
            is_open,
            false,
            SelectLayout::Fit,
            palette,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_select("tps-model", cx);
            }),
            move |val, _, cx| {
                let _ = entity_model.update(cx, |this, cx| {
                    this.tps_model_id = Some(val);
                    this.tps_tier = None;
                    this.open_select = None;
                    cx.notify();
                });
            },
        ));
    }
    if tiers.len() > 1 {
        controls = controls.child(render_tier_select(
            "tps-tier",
            selected_tier,
            &tiers,
            view.is_select_open("tps-tier"),
            SelectLayout::Fit,
            palette,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_select("tps-tier", cx);
            }),
            move |tier, cx| {
                let _ = entity_tier.update(cx, |this, cx| {
                    this.tps_tier = Some(tier);
                    this.close_select(cx);
                });
            },
        ));
    }

    let chart = RadarPlot::cached(
        &mut view.radar_plots.tps,
        snapshot,
        index,
        currency,
        palette,
        PlotKind::Tps(selected),
        cx,
    );

    div()
        .w_full()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .shadow(palette.card_shadow())
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child("近 7 天输出 TPS 监控"),
                                )
                                .child(
                                    div()
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(tps_border)
                                        .bg(tps_bg)
                                        .px(px(7.0))
                                        .py(px(1.5))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(tps_fg)
                                        .child(throttle_label(active_tps.status)),
                                )
                                .when(active_tps.last_tps_is_stale, |row| {
                                    row.child(
                                        div()
                                            .rounded(px(6.0))
                                            .border_1()
                                            .border_color(palette.warn_soft_border)
                                            .bg(palette.warn_soft_bg)
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_warn)
                                            .child("旧样本"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(px(11.5))
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "P50 {} t/s · P90 {} t/s · 本周均值 {} t/s · 有效样本 {}/{}",
                                    format_tps(active_tps.baseline_7d_p50_tps),
                                    format_tps(active_tps.baseline_7d_p90_tps),
                                    format_tps(active_tps.cycle_mean_tps),
                                    active_tps.timed_samples,
                                    active_tps.total_requests
                                )),
                        ),
                )
                .child(controls),
        )
        .child(chart)
}

fn render_heatmap_section(
    view: &mut MainPanelView,
    snapshot: &Arc<PublishedSnapshots>,
    index: usize,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let range = view.heatmap_range;
    let vm = &snapshot.dashboard;
    let usage_history_from = &vm.usage_history_from;
    let beside = range == HeatmapRange::Days90 || (range == HeatmapRange::Days180 && !view.compact);
    let chart = RadarPlot::cached(
        &mut view.radar_plots.heatmap,
        snapshot,
        index,
        currency,
        palette,
        PlotKind::Heatmap { range, beside },
        cx,
    );

    let range_btn = |target: HeatmapRange, id: &'static str| {
        let active = range == target;
        div()
            .id(id)
            .px(px(9.0))
            .py(px(3.5))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if active {
                pal.brand_agy_soft
            } else {
                gpui::transparent_black()
            })
            .text_size(px(11.0))
            .font_weight(if active {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(if active {
                pal.brand_agy_text
            } else {
                pal.text_secondary
            })
            .hover(move |s| {
                if active {
                    s.bg(pal.brand_agy_soft_hover)
                } else {
                    s.bg(pal.bg_surface_hover).text_color(pal.text_primary)
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.heatmap_range = target;
                cx.notify();
            }))
            .child(target.label())
    };

    div()
        .w_full()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .shadow(palette.card_shadow())
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("每日用量热力图"),
                        )
                        .when(!usage_history_from.is_empty(), |row| {
                            row.child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(11.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("账本起始 {usage_history_from}")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .p(px(2.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .child(range_btn(HeatmapRange::Days90, "heatmap-90d"))
                        .child(range_btn(HeatmapRange::Days180, "heatmap-180d"))
                        .child(range_btn(HeatmapRange::Days365, "heatmap-365d")),
                ),
        )
        .child(chart)
}

fn render_weekly_bill_section(
    snapshot: Arc<PublishedSnapshots>,
    provider_index: usize,
    currency: CurrencyMode,
    palette: &ThemePalette,
) -> gpui::Div {
    let provider = &snapshot.dashboard.providers[provider_index];
    let count = provider.weekly.len().min(54);
    let mut table = div()
        .flex_shrink_0()
        .w_full()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette.border_inner)
        .overflow_hidden()
        .flex()
        .flex_col();

    table = table.child(
        div()
            .w_full()
            .bg(palette.bg_surface)
            .px(px(12.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(palette.border_inner)
            .flex()
            .flex_row()
            .gap(px(8.0))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(div().w(px(210.0)).child("本地自然周"))
            .child(div().w(px(45.0)).text_right().child("活跃天"))
            .child(div().w(px(55.0)).text_right().child("请求"))
            .child(div().w(px(65.0)).text_right().child("总 Token"))
            .child(div().w(px(48.0)).text_right().child("缓存率"))
            .child(div().flex_1().text_right().child("等效费用"))
            .child(div().w(px(66.0)).text_right().child("较上周")),
    );

    if count == 0 {
        table = table.child(
            div()
                .p(px(16.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child("暂无自然周账单记录"),
        );
    } else {
        let pal = *palette;
        let pid = provider.provider;
        let list = gpui::uniform_list(
            SharedString::from(format!("weekly-bills-{pid:?}")),
            count,
            move |range, _, _| {
                let palette = &pal;
                let usage_history_from = snapshot.dashboard.usage_history_from.as_str();
                let weeks = &snapshot.dashboard.providers[provider_index].weekly;
                range
                    .map(|idx| {
                        let w = &weeks[weeks.len() - 1 - idx];
                        let is_current = idx == 0;
                        let at_boundary = !usage_history_from.is_empty()
                            && w.week_start.as_str() <= usage_history_from
                            && usage_history_from <= w.week_end.as_str();
                        let mut label_row = div()
                            .w(px(210.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(11.5))
                                    .text_color(palette.text_primary)
                                    .child(format!("{} ~ {}", w.week_start, w.week_end)),
                            );
                        if is_current {
                            label_row = label_row.child(tiny_tag(
                                "进行中",
                                palette.brand_agy_soft,
                                palette.brand_agy_text,
                            ));
                        }
                        if at_boundary {
                            label_row = label_row.child(tiny_tag(
                                "留存边界",
                                palette.warn_soft_bg,
                                palette.text_warn,
                            ));
                        }

                        let wow_color = match w.wow_cost_delta_pct {
                            Some(v) if v > 15.0 => palette.text_warn,
                            Some(v) if v < -15.0 => palette.text_good,
                            _ => palette.text_secondary,
                        };

                        div()
                            .h(px(42.0))
                            .w_full()
                            .px(px(12.0))
                            .py(px(7.0))
                            .border_b_1()
                            .border_color(palette.border_inner)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(11.5))
                            .child(label_row)
                            .child(
                                div()
                                    .w(px(45.0))
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_color(palette.text_secondary)
                                    .child(format!("{} 天", w.active_days)),
                            )
                            .child(
                                div()
                                    .w(px(55.0))
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_color(palette.text_secondary)
                                    .child(format_u64_commas(w.requests)),
                            )
                            .child(
                                div()
                                    .w(px(65.0))
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_color(palette.text_primary)
                                    .child(format_tokens(w.total_tokens, true)),
                            )
                            .child(
                                div()
                                    .w(px(48.0))
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_color(palette.text_secondary)
                                    .child(format!("{:.1}%", w.cache_hit_rate_pct)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(format_money(
                                        Some(w.cost_usd),
                                        Some(w.cost_cny),
                                        currency,
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(66.0))
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_color(wow_color)
                                    .child(format_signed_pct(w.wow_cost_delta_pct)),
                            )
                    })
                    .collect::<Vec<_>>()
            },
        )
        .w_full()
        .h(px(count.min(8) as f32 * 42.0))
        .flex_shrink_0();
        table = table.child(list);
    }

    div()
        .w_full()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .shadow(palette.card_shadow())
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child("自然周账单与环比"),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child(format!("最近 {count} 周（按周一至周日汇总）")),
                ),
        )
        .child(table)
}

fn mini_kpi(
    label: &'static str,
    value: String,
    sub: String,
    value_color: gpui::Hsla,
    palette: &ThemePalette,
) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette.border_inner)
        .bg(palette.bg_surface)
        .px(px(11.0))
        .py(px(9.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(palette.text_secondary)
                .child(label),
        )
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(15.5))
                .font_weight(FontWeight::BOLD)
                .text_color(value_color)
                .child(value),
        )
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(10.5))
                .text_color(palette.text_muted)
                .child(sub),
        )
}

fn legend_item(color: gpui::Hsla, label: impl Into<SharedString>) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(div().w(px(9.0)).h(px(9.0)).rounded(px(2.5)).bg(color))
        .child(label.into())
}

fn tiny_tag(text: impl Into<SharedString>, bg: gpui::Hsla, fg: gpui::Hsla) -> gpui::Div {
    div()
        .rounded(px(4.0))
        .bg(bg)
        .px(px(5.0))
        .py(px(0.5))
        .text_size(px(9.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(text.into())
}
