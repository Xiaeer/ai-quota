use std::cell::Cell;
use std::rc::Rc;

use chrono::Utc;
use gpui::{
    div, img, prelude::*, px, AnyElement, Bounds, Context, FontWeight, ObjectFit, Pixels, Window,
};
use quota_core::model::{CurrencyMode, DashboardViewModel, ProviderView};

use crate::assets::embedded_image;
use crate::format::{
    format_money, format_signed_pct, format_tokens, format_tps, format_usd, freshness_label,
    is_old_tps, throttle_label,
};
use crate::state::QuotaStore;
use crate::theme::{mono_font_family, ResolvedTheme, ThemePalette};
use crate::views::charts::spending_trend::render_spending_trend_chart;
use crate::views::components::quota_card::{
    provider_logo_path, render_money_inline, render_quota_card,
};
use crate::views::panel::MainPanelView;
use crate::views::sparkline::render_sparkline;

pub(super) struct SpendingTrend {
    store: gpui::Entity<QuotaStore>,
    days: usize,
    hovered: Option<usize>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl SpendingTrend {
    pub(super) fn new(store: gpui::Entity<QuotaStore>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, store, cx| {
            if store.read(cx).main_panel_visible {
                cx.notify();
            }
        })
        .detach();
        Self {
            store,
            days: 14,
            hovered: None,
            bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }
}

impl Render for SpendingTrend {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let Some(snapshot) = &store.snapshot else {
            return div().into_any_element();
        };
        let vm = &snapshot.dashboard;
        let currency = store.active_currency();
        let palette = ThemePalette::for_theme(ResolvedTheme::resolve(
            &store.config.desktop.theme,
            window.appearance(),
        ));
        let enabled = |id| vm.providers.iter().any(|p| p.provider == id && p.enabled);
        let agy_enabled = enabled(quota_core::model::ProviderId::Antigravity);
        let cdx_enabled = enabled(quota_core::model::ProviderId::Codex);
        let total_daily = vm.combined.combined_daily.len();
        let slice_start = total_daily.saturating_sub(self.days);
        let visible_days = &vm.combined.combined_daily[slice_start..];
        let entity = cx.entity().downgrade();
        render_spending_trend_chart(
            visible_days,
            vm.usd_to_cny,
            currency,
            agy_enabled,
            cdx_enabled,
            self.hovered,
            Rc::clone(&self.bounds),
            &palette,
            move |idx, _window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    if this.hovered != idx {
                        this.hovered = idx;
                        cx.notify();
                    }
                });
            },
        )
    }
}

pub fn render_overview_tab(
    view: &MainPanelView,
    vm: &DashboardViewModel,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &Context<MainPanelView>,
) -> AnyElement {
    let now_ms = Utc::now().timestamp_millis();

    // 1. Four KPI cards
    let c = &vm.combined;
    let kpi_row = div()
        .w_full()
        .flex()
        .flex_row()
        .gap(px(12.0))
        .child(render_kpi_card(
            "本周双平台等效 API 价值",
            render_money_inline(
                Some(c.weekly_cost_usd),
                Some(c.weekly_cost_cny),
                currency,
                px(20.0),
                px(13.0),
                FontWeight::BOLD,
                palette.text_primary,
                palette.text_secondary,
            )
            .into_any_element(),
            format!(
                "今日消耗 {}",
                format_money(Some(c.today_cost_usd), Some(c.today_cost_cny), currency)
            ),
            palette,
        ))
        .child(render_kpi_card(
            "折合月度价值 & 回本倍率",
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap(px(8.0))
                .font_family(mono_font_family())
                .child(
                    div()
                        .text_size(px(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if c.roi_multiplier.is_some_and(|r| r >= 1.0) {
                            palette.text_good
                        } else {
                            palette.text_primary
                        })
                        .child(
                            c.roi_multiplier
                                .map(|r| format!("{r:.1}×"))
                                .unwrap_or_else(|| "—".to_owned()),
                        ),
                )
                .into_any_element(),
            format!(
                "月等值 {} / 订阅 {}",
                format_money(
                    Some(c.monthly_projected_usd),
                    Some(c.monthly_projected_cny),
                    currency
                ),
                format_usd(Some(c.combined_subscription_monthly_usd))
            ),
            palette,
        ))
        .child(render_kpi_card(
            "本周缓存节省费用",
            render_money_inline(
                Some(c.total_cache_savings_usd),
                Some(c.total_cache_savings_cny),
                currency,
                px(20.0),
                px(13.0),
                FontWeight::BOLD,
                palette.text_good,
                palette.text_secondary,
            )
            .into_any_element(),
            "Prompt Cache 命中直省".to_owned(),
            palette,
        ))
        .child(render_kpi_card(
            "综合缓存命中率",
            div()
                .font_family(mono_font_family())
                .text_size(px(20.0))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_info)
                .child(format!("{:.1}%", c.overall_cache_hit_rate_pct))
                .into_any_element(),
            "双平台本周期加权命中率".to_owned(),
            palette,
        ));

    // 2. Dual Provider Summary Cards
    let enabled_providers: Vec<&ProviderView> = vm.providers.iter().filter(|p| p.enabled).collect();
    let mut providers_row = div().w_full().flex().flex_row().gap(px(14.0));
    if enabled_providers.is_empty() {
        providers_row = providers_row.child(
            div()
                .w_full()
                .rounded(px(14.0))
                .border_1()
                .border_color(palette.border_subtle)
                .bg(palette.bg_card)
                .p(px(24.0))
                .text_size(px(13.0))
                .text_color(palette.text_secondary)
                .child("当前未启用任何监控平台，请在「价格表与设置」中开启 Antigravity 或 Codex。"),
        );
    } else {
        for p in &enabled_providers {
            providers_row =
                providers_row.child(render_provider_summary_card(p, currency, now_ms, palette));
        }
    }

    let pal = *palette;
    let trend_days = view.trend.read(cx).days;
    let agy_enabled = vm
        .providers
        .iter()
        .any(|p| p.provider == quota_core::model::ProviderId::Antigravity && p.enabled);
    let cdx_enabled = vm
        .providers
        .iter()
        .any(|p| p.provider == quota_core::model::ProviderId::Codex && p.enabled);

    // The quota countdown repaints every second. Reuse the plot until its data or focus changes.
    let trend_chart = gpui::AnyView::from(view.trend.clone()).cached(
        gpui::StyleRefinement::default()
            .w_full()
            .h(px(crate::views::charts::spending_trend::CHART_HEIGHT))
            .flex_shrink_0(),
    );

    let mut legend = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .text_size(px(11.5))
        .text_color(palette.text_secondary);
    if agy_enabled {
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .w(px(8.0))
                        .h(px(8.0))
                        .rounded(px(2.0))
                        .bg(palette.chart_bar_agy),
                )
                .child("Antigravity"),
        );
    }
    if cdx_enabled {
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .w(px(8.0))
                        .h(px(8.0))
                        .rounded(px(2.0))
                        .bg(palette.chart_bar_cdx),
                )
                .child("Codex"),
        );
    }

    let range_btn = |days_opt: usize, label: &'static str, active: bool| {
        div()
            .id(if days_opt == 14 {
                "trend-14d"
            } else {
                "trend-30d"
            })
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if active {
                pal.brand_agy_soft
            } else {
                gpui::transparent_black()
            })
            .text_size(px(11.5))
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
                this.trend.update(cx, |plot, cx| {
                    plot.days = days_opt;
                    plot.hovered = None;
                    cx.notify();
                });
                cx.notify();
            }))
            .child(label)
    };

    let trend_card = div()
        .w_full()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("每日等效 API 消费趋势"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_secondary)
                                .child("按本地自然日堆叠统计各平台等效 API 消耗"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(14.0))
                        .child(legend)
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
                                .child(range_btn(14, "14 天", trend_days == 14))
                                .child(range_btn(30, "30 天", trend_days == 30)),
                        ),
                ),
        )
        .child(trend_chart);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(kpi_row)
        .child(providers_row)
        .child(trend_card)
        .into_any_element()
}

fn render_kpi_card(
    title: &'static str,
    value_el: AnyElement,
    subtitle: String,
    palette: &ThemePalette,
) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .rounded(px(13.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .px(px(15.0))
        .py(px(13.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(title),
        )
        .child(value_el)
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(11.0))
                .text_color(palette.text_muted)
                .overflow_hidden()
                .whitespace_nowrap()
                .child(subtitle),
        )
}

fn render_provider_summary_card(
    provider: &ProviderView,
    currency: CurrencyMode,
    now_ms: i64,
    palette: &ThemePalette,
) -> gpui::Div {
    let pid = provider.provider;
    let radar = &provider.anti_nerf;
    let throttle = &provider.anti_throttle;
    let cap = &provider.capacity;

    let mut left_id = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            img(embedded_image(provider_logo_path(pid)))
                .size(px(24.0))
                .flex_shrink_0()
                .object_fit(ObjectFit::Contain),
        )
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(provider.display_name.clone()),
        );

    if let Some(plan) = &provider.plan_tier {
        left_id = left_id.child(
            div()
                .rounded(px(6.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .px(px(6.0))
                .py(px(1.5))
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(plan.to_ascii_uppercase()),
        );
    }

    let full_week_text = match radar.inferred_full_week_usd {
        Some(usd) => format!(
            "满周估值 {}",
            format_money(Some(usd), radar.inferred_full_week_cny, currency)
        ),
        None => format!(
            "本周已用 {}",
            format_money(
                Some(radar.used_cycle_usd),
                Some(radar.used_cycle_cny),
                currency
            )
        ),
    };

    let (nerf_bg, nerf_border, nerf_fg) = palette.anti_nerf_colors(radar.status);
    let nerf_badge = match radar.delta_vs_baseline_pct {
        Some(delta) => format!(
            "近{}周 {}",
            radar.baseline_sample_count.max(1),
            format_signed_pct(Some(delta))
        ),
        None => "首周建档".to_owned(),
    };

    let stale_tps = throttle.last_tps_is_stale || is_old_tps(throttle.last_tps_at_ms, now_ms);
    let (tps_bg, tps_border, tps_fg) = palette.throttle_colors(throttle.status, stale_tps);

    let cap_main = match cap.inferred_full_week_input_tokens {
        Some(tok) => format!("满周≈{}", format_tokens(tok, true)),
        None => "容量摸底中".to_owned(),
    };

    let decision_strip = div()
        .w_full()
        .flex()
        .flex_row()
        .gap(px(8.0))
        // Col 1: Capacity
        .child(
            div()
                .flex_1()
                .min_w_0()
                .rounded(px(9.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .p(px(9.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .child("容量摸底 (满周输入)"),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_info)
                        .child(cap_main),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(format!(
                            "已用 {} · 缓存 {:.1}%",
                            format_tokens(cap.used_input_tokens, true),
                            cap.cache_hit_rate_pct
                        )),
                ),
        )
        // Col 2: Anti-Nerf
        .child(
            div()
                .flex_1()
                .min_w_0()
                .rounded(px(9.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .p(px(9.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_muted)
                        .child("防降额基线"),
                )
                .child(
                    div().flex().flex_row().items_center().gap(px(4.0)).child(
                        div()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(nerf_border)
                            .bg(nerf_bg)
                            .px(px(5.0))
                            .py(px(1.0))
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(nerf_fg)
                            .child(nerf_badge),
                    ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(radar.note.clone()),
                ),
        )
        // Col 3: Anti-Throttle TPS
        .child(
            div()
                .flex_1()
                .min_w_0()
                .rounded(px(9.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .p(px(9.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child("防限速 TPS"),
                        )
                        .child(
                            div()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(tps_border)
                                .bg(tps_bg)
                                .px(px(4.0))
                                .text_size(px(9.5))
                                .text_color(tps_fg)
                                .child(if stale_tps {
                                    "旧样本"
                                } else {
                                    throttle_label(throttle.status)
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(format!("{} t/s", format_tps(throttle.last_tps))),
                        )
                        .child(render_sparkline(
                            &throttle.recent_sparkline,
                            throttle.baseline_7d_tps,
                            throttle.status,
                            palette,
                            52.0,
                            18.0,
                        )),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(format!("均 {} t/s", format_tps(throttle.cycle_mean_tps))),
                ),
        );

    div()
        .flex_1()
        .min_w_0()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .p(px(15.0))
        .flex()
        .flex_col()
        .gap(px(11.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(left_id)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(px(11.5))
                                .text_color(palette.text_secondary)
                                .child(full_week_text),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.freshness_color(provider.freshness))
                                .child(freshness_label(provider.freshness)),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(render_quota_card(
                    "5 小时额度",
                    provider.five_hour_quota.as_ref(),
                    now_ms,
                    palette,
                ))
                .child(render_quota_card(
                    "周额度",
                    provider.weekly_quota.as_ref(),
                    now_ms,
                    palette,
                )),
        )
        .child(decision_strip)
}
