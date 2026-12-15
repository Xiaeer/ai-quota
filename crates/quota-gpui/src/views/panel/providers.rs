use std::collections::HashSet;

use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, SharedString};
use quota_core::model::{
    CurrencyMode, DashboardViewModel, ModelBreakdownView, ProviderId, ProviderView,
    SessionRequestCursor, SessionRequestsQuery, SessionSummaryView, UsageAggregateView,
};

use crate::format::{
    format_duration_ms, format_month_day_time, format_month_day_time_sec, format_rate_per_m,
    format_tokens, format_tps, format_u64_commas, format_usd, tier_label,
};
use crate::state::HostCommand;
use crate::theme::{mono_font_family, ui_font_family, ThemePalette};
use crate::views::components::quota_card::render_money_inline;
use crate::views::components::select::{render_select, SelectLayout, SelectOption};
use crate::views::panel::radar::render_provider_switcher;
use crate::views::panel::{MainPanelView, SessionOrder};

pub fn render_providers_tab(
    view: &MainPanelView,
    vm: &DashboardViewModel,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> AnyElement {
    let enabled: Vec<&ProviderView> = vm.providers.iter().filter(|p| p.enabled).collect();
    if enabled.is_empty() {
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
    }

    let provider = enabled
        .iter()
        .copied()
        .find(|p| p.provider == view.providers_tab_provider)
        .unwrap_or(enabled[0]);

    let switcher =
        render_provider_switcher(&enabled, provider.provider, palette, cx, |this, pid| {
            this.providers_tab_provider = pid;
            this.expanded_model_key = None;
            this.expanded_session_id = None;
            this.session_page_cursors = vec![None];
            this.session_page_index = 0;
            this.session_revision = None;
        });

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(switcher)
        .child(render_windows_table(
            provider,
            currency,
            view.compact,
            palette,
        ))
        .child(render_models_table(
            view,
            provider,
            vm.usd_to_cny,
            currency,
            palette,
            cx,
        ))
        .child(render_sessions_section(
            view, provider, currency, palette, cx,
        ))
        .into_any_element()
}

// Give headers and rows identical, non-shrinking numeric columns. The label
// column (or the two cost columns in the window summary) gets the remaining space.
fn column(width: f32) -> gpui::Div {
    div().w(px(width)).flex_shrink_0()
}

fn cost_column(compact: bool) -> gpui::Div {
    column(if compact { 82.0 } else { 136.0 }).text_right()
}

fn table_amount(
    usd: f64,
    cny: f64,
    currency: CurrencyMode,
    compact: bool,
    palette: &ThemePalette,
    savings: bool,
) -> gpui::Div {
    let (weight, color) = if savings {
        (FontWeight::NORMAL, palette.text_good)
    } else {
        (FontWeight::SEMIBOLD, palette.text_primary)
    };
    render_money_inline(
        Some(usd),
        Some(cny),
        currency,
        px(11.5),
        px(10.5),
        weight,
        color,
        palette.text_secondary,
    )
    .w_full()
    .whitespace_nowrap()
    .gap_y(px(0.0))
    .when(compact, |row| row.flex_col().items_end())
    .when(!compact, |row| row.flex_wrap().justify_end())
}

struct CellTooltip {
    text: SharedString,
    palette: ThemePalette,
}

impl Render for CellTooltip {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(440.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(self.palette.border_subtle)
            .bg(self.palette.bg_elevated)
            .shadow(self.palette.card_shadow())
            .font_family(ui_font_family())
            .text_size(px(12.0))
            .text_color(self.palette.text_primary)
            .child(self.text.clone())
    }
}

fn labeled_cell(
    id: (&'static str, usize),
    text: String,
    palette: ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(1.5))
        .tooltip(move |_, cx| {
            cx.new(|_| CellTooltip {
                text: text.clone().into(),
                palette,
            })
            .into()
        })
}

fn cell_line() -> gpui::Div {
    // Using nowrap here would cache GPUI's first (intrinsic) measurement,
    // which may have zero width while the flex container is being sized.
    div().w_full().line_clamp(1).text_ellipsis()
}

fn render_windows_table(
    provider: &ProviderView,
    currency: CurrencyMode,
    compact: bool,
    palette: &ThemePalette,
) -> gpui::Div {
    let w = &provider.windows;
    let gap = px(if compact { 8.0 } else { 12.0 });
    let label_col = || column(if compact { 132.0 } else { 154.0 });
    let requests_col = || column(if compact { 52.0 } else { 58.0 }).text_right();
    let tokens_col = || column(if compact { 58.0 } else { 68.0 }).text_right();
    let cache_col = || column(if compact { 60.0 } else { 72.0 }).text_right();
    let tps_col = || column(if compact { 64.0 } else { 72.0 }).text_right();
    let cost_col = || div().flex_1().min_w_0().text_right();
    let rows: [(&str, Option<&str>, &UsageAggregateView); 5] = [
        (
            "本 5 小时周期",
            Some(if w.five_hour_is_quota_aligned {
                "官方对齐"
            } else {
                "滚动"
            }),
            &w.five_hour,
        ),
        ("今日累计", None, &w.today),
        (
            "当前周周期",
            Some(if w.this_week_is_quota_aligned {
                "官方对齐"
            } else {
                "滚动"
            }),
            &w.this_week,
        ),
        ("近 7 天滚动", None, &w.rolling_7d),
        ("账本留存全部", None, &w.all_time),
    ];

    let mut table = div()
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
            .py(px(7.5))
            .border_b_1()
            .border_color(palette.border_inner)
            .flex()
            .flex_row()
            .gap(gap)
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(label_col().child("统计窗口"))
            .child(requests_col().child("请求"))
            .child(tokens_col().child("总输入"))
            .child(cache_col().child("缓存命中率"))
            .child(tokens_col().child("总输出"))
            .child(tps_col().child("均值 TPS"))
            .child(cost_col().child("缓存节省"))
            .child(cost_col().child("等效费用")),
    );

    let pal = *palette;
    for (row_idx, (label, tag, agg)) in rows.into_iter().enumerate() {
        let mut name_cell = label_col()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap_x(px(6.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(label),
            );
        if let Some(t) = tag {
            name_cell = name_cell.child(
                div()
                    .rounded(px(4.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_inner)
                    .px(px(4.5))
                    .py(px(0.5))
                    .text_size(px(9.5))
                    .text_color(palette.text_muted)
                    .child(t),
            );
        }

        table = table.child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(palette.border_inner)
                .when(row_idx % 2 == 1, |el| el.bg(palette.bg_surface))
                .hover(move |s| s.bg(pal.bg_surface_hover))
                .flex()
                .flex_row()
                .items_center()
                .gap(gap)
                .text_size(px(11.5))
                .child(name_cell)
                .child(
                    requests_col()
                        .font_family(mono_font_family())
                        .text_color(palette.text_secondary)
                        .child(format_u64_commas(agg.requests)),
                )
                .child(
                    tokens_col()
                        .font_family(mono_font_family())
                        .text_color(palette.text_primary)
                        .child(format_tokens(agg.total_input_tokens, true)),
                )
                .child(
                    cache_col()
                        .font_family(mono_font_family())
                        .text_color(palette.text_warn)
                        .child(format!("{:.1}%", agg.cache_hit_rate_pct)),
                )
                .child(
                    tokens_col()
                        .font_family(mono_font_family())
                        .text_color(palette.text_primary)
                        .child(format_tokens(agg.output_tokens, true)),
                )
                .child(
                    tps_col()
                        .font_family(mono_font_family())
                        .text_color(palette.text_secondary)
                        .child(format!("{} t/s", format_tps(agg.avg_tps))),
                )
                .child(cost_col().child(table_amount(
                    agg.cache_savings_usd,
                    agg.cache_savings_cny,
                    currency,
                    compact,
                    palette,
                    true,
                )))
                .child(cost_col().child(table_amount(
                    agg.total_cost_usd,
                    agg.total_cost_cny,
                    currency,
                    compact,
                    palette,
                    false,
                ))),
        );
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
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child("多时间窗口用量汇总"),
        )
        .child(table)
}

fn render_models_table(
    view: &MainPanelView,
    provider: &ProviderView,
    fx: f64,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let models = &provider.models_this_week;
    let compact = view.compact;
    let gap = px(if compact { 8.0 } else { 10.0 });
    let tier_col = || column(124.0);
    let requests_col = || column(52.0).text_right();
    let input_col = || column(if compact { 74.0 } else { 78.0 }).text_right();
    let output_col = || column(if compact { 58.0 } else { 62.0 }).text_right();
    let tps_col = || column(if compact { 91.0 } else { 96.0 }).text_right();
    let share_col = || column(46.0).text_right();

    let mut table = div()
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
            .py(px(7.5))
            .border_b_1()
            .border_color(palette.border_inner)
            .flex()
            .flex_row()
            .gap(gap)
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(div().flex_1().min_w_0().child("模型（点击展开计费明细）"))
            .when(!compact, |row| row.child(tier_col().child("档位 / 来源")))
            .child(requests_col().child("请求"))
            .child(input_col().child("输入 / 缓存率"))
            .child(output_col().child("输出"))
            .child(tps_col().child("TPS (上次/均)"))
            .child(share_col().child("占比"))
            .child(cost_column(compact).child("等效金额")),
    );

    if models.is_empty() {
        table = table.child(
            div()
                .p(px(16.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child("当前周周期暂无模型请求记录"),
        );
    } else {
        for (idx, m) in models.iter().enumerate() {
            let key = format!("{}:{:?}", m.model_id, m.service_tier);
            let expanded = view.expanded_model_key.as_deref() == Some(key.as_str());
            let key_click = key.clone();
            let (src_bg, src_fg) = pricing_source_colors(&m.pricing_source, palette);
            let badges = || {
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .rounded(px(4.0))
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_inner)
                            .px(px(5.0))
                            .py(px(0.5))
                            .text_size(px(10.0))
                            .text_color(palette.text_secondary)
                            .child(tier_label(m.service_tier)),
                    )
                    .child(
                        div()
                            .rounded(px(4.0))
                            .bg(src_bg)
                            .px(px(5.0))
                            .py(px(0.5))
                            .text_size(px(10.0))
                            .text_color(src_fg)
                            .child(m.pricing_source.clone()),
                    )
            };
            let model = labeled_cell(
                ("model-name", idx),
                format!("{}\n{}", m.display_name, m.model_id),
                pal,
            )
            .flex_1()
            .min_w_0()
            .child(
                cell_line()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(format!(
                        "{} {}",
                        if expanded { "▾" } else { "▸" },
                        m.display_name
                    )),
            )
            .child(
                cell_line()
                    .font_family(mono_font_family())
                    .text_size(px(10.0))
                    .text_color(palette.text_muted)
                    .child(m.model_id.clone()),
            )
            .when(compact, |cell| cell.child(badges()));

            table = table.child(
                div()
                    .id(SharedString::from(format!("model-row-{idx}")))
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(palette.border_inner)
                    .bg(if expanded {
                        palette.bg_surface
                    } else {
                        gpui::transparent_black()
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.bg_surface_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.expanded_model_key.as_deref() == Some(key_click.as_str()) {
                            this.expanded_model_key = None;
                        } else {
                            this.expanded_model_key = Some(key_click.clone());
                        }
                        cx.notify();
                    }))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(gap)
                    .text_size(px(11.5))
                    .child(model)
                    .when(!compact, |row| row.child(tier_col().child(badges())))
                    .child(
                        requests_col()
                            .font_family(mono_font_family())
                            .text_color(palette.text_secondary)
                            .child(format_u64_commas(m.stats.requests)),
                    )
                    .child(
                        input_col()
                            .flex()
                            .flex_col()
                            .items_end()
                            .font_family(mono_font_family())
                            .child(
                                div()
                                    .text_color(palette.text_primary)
                                    .child(format_tokens(m.stats.total_input_tokens, true)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(palette.text_warn)
                                    .child(format!("{:.1}%", m.stats.cache_hit_rate_pct)),
                            ),
                    )
                    .child(
                        output_col()
                            .font_family(mono_font_family())
                            .text_color(palette.text_primary)
                            .child(format_tokens(m.stats.output_tokens, true)),
                    )
                    .child(
                        tps_col()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "{} / {}",
                                format_tps(m.stats.last_tps),
                                format_tps(m.stats.avg_tps)
                            )),
                    )
                    .child(
                        share_col()
                            .font_family(mono_font_family())
                            .text_color(palette.text_secondary)
                            .child(format!("{:.1}%", m.cost_share_pct)),
                    )
                    .child(cost_column(compact).child(table_amount(
                        m.stats.total_cost_usd,
                        m.stats.total_cost_cny,
                        currency,
                        compact,
                        palette,
                        false,
                    ))),
            );

            if expanded {
                table = table.child(render_model_price_details(
                    m, fx, currency, compact, palette,
                ));
            }
        }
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
                        .child("当前周模型维度拆解"),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child(format!(
                            "共 {} 项 · 点击行展开分桶费用与历史调价周期",
                            models.len()
                        )),
                ),
        )
        .child(table)
}

fn render_model_price_details(
    m: &ModelBreakdownView,
    fx: f64,
    currency: CurrencyMode,
    compact: bool,
    palette: &ThemePalette,
) -> gpui::Div {
    let tc = &m.stats.token_costs;
    let buckets = [
        (
            "未缓存输入",
            m.stats.uncached_input_tokens,
            tc.uncached_input_usd,
        ),
        ("缓存读", m.stats.cache_read_tokens, tc.cached_input_usd),
        (
            "缓存写",
            m.stats.cache_write_tokens,
            tc.cache_write_input_usd,
        ),
        ("总输出", m.stats.output_tokens, tc.output_usd),
    ];

    let mut bucket_row = div().w_full().flex().flex_row().gap(px(8.0));
    for (label, tokens, cost_usd) in buckets {
        bucket_row = bucket_row.child(
            div()
                .flex_1()
                .min_w_0()
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .px(px(10.0))
                .py(px(7.0))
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
                    render_money_inline(
                        Some(cost_usd),
                        Some(cost_usd * fx),
                        currency,
                        px(12.0),
                        px(10.5),
                        FontWeight::SEMIBOLD,
                        palette.text_primary,
                        palette.text_secondary,
                    )
                    .flex_wrap()
                    .whitespace_nowrap()
                    .gap_y(px(0.0)),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .child(format!("{} tokens", format_tokens(tokens, true))),
                ),
        );
    }

    let summary_line = format!(
        "推理输出：{} ({}) · 超长上下文请求：{} 次 (溢价 {}) · 价格覆盖率：{:.1}%",
        format_tokens(m.stats.reasoning_tokens, true),
        format_usd(Some(tc.reasoning_output_usd)),
        format_u64_commas(m.stats.long_context_requests),
        format_usd(Some(tc.long_context_premium_usd)),
        m.stats.coverage_percent
    );

    let mut drawer = div()
        .w_full()
        .bg(palette.bg_elevated)
        .border_b_1()
        .border_color(palette.border_inner)
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(bucket_row)
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(11.0))
                .text_color(palette.text_secondary)
                .child(summary_line),
        );

    if !m.price_periods.is_empty() {
        let period_col = || column(if compact { 180.0 } else { 220.0 });
        let rate_col = || div().flex_1().min_w_0().text_right();
        let requests_col = || column(52.0).text_right();
        let mut ptable = div()
            .w_full()
            .rounded(px(8.0))
            .border_1()
            .border_color(palette.border_inner)
            .overflow_hidden()
            .flex()
            .flex_col();

        ptable = ptable.child(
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
                .child(period_col().child("历史调价周期 / 版本"))
                .child(rate_col().child("输入 $/M"))
                .child(rate_col().child("缓存读 $/M"))
                .child(rate_col().child("缓存写 $/M"))
                .child(rate_col().child("输出 $/M"))
                .child(requests_col().child("请求"))
                .child(cost_column(compact).child("等效费用")),
        );

        for p in &m.price_periods {
            let from = p
                .effective_from_ms
                .map(format_month_day_time)
                .unwrap_or_else(|| "早期".to_owned());
            let to = p
                .effective_to_ms
                .map(format_month_day_time)
                .unwrap_or_else(|| "至今".to_owned());
            ptable = ptable.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(5.5))
                    .border_b_1()
                    .border_color(palette.border_inner)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .font_family(mono_font_family())
                    .text_size(px(11.0))
                    .text_color(palette.text_secondary)
                    .child(
                        period_col()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_color(palette.text_primary)
                                    .child(format!("{from} ~ {to}")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(palette.text_muted)
                                    .child(p.version.clone()),
                            ),
                    )
                    .child(rate_col().child(format_rate_per_m(p.input_per_m)))
                    .child(rate_col().child(format_rate_per_m(p.cache_read_per_m)))
                    .child(rate_col().child(format_rate_per_m(p.cache_write_per_m)))
                    .child(rate_col().child(format_rate_per_m(p.output_per_m)))
                    .child(requests_col().child(format_u64_commas(p.requests)))
                    .child(cost_column(compact).child(table_amount(
                        p.equivalent_usd,
                        p.equivalent_usd * fx,
                        currency,
                        compact,
                        palette,
                        false,
                    ))),
            );
        }
        drawer = drawer.child(ptable);
    }

    drawer
}

fn render_sessions_section(
    view: &MainPanelView,
    provider: &ProviderView,
    currency: CurrencyMode,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let compact = view.compact;
    let gap = px(if compact { 8.0 } else { 12.0 });
    let model_width = if compact { 128.0 } else { 152.0 };
    let activity_col = || column(if compact { 78.0 } else { 90.0 });
    let requests_col = || column(76.0).text_right();
    let tokens_col = || column(if compact { 82.0 } else { 74.0 }).text_right();
    let cache_col = || column(54.0).text_right();
    let query_lower = view.session_search_query.trim().to_ascii_lowercase();
    let visible_sessions = filter_and_sort_sessions(provider, view.session_order, &query_lower);

    let order_opts = [
        SelectOption::new("cost", "按费用排序"),
        SelectOption::new("tokens", "按 Token 排序"),
        SelectOption::new("recent", "按最近活动排序"),
    ];
    let entity_order = cx.entity().downgrade();
    let order_select = render_select(
        "session-order",
        view.session_order.as_value(),
        &order_opts,
        view.is_select_open("session-order"),
        false,
        SelectLayout::Fit,
        palette,
        cx.listener(|this, _, _, cx| {
            cx.stop_propagation();
            this.toggle_select("session-order", cx);
        }),
        move |val, _, cx| {
            let _ = entity_order.update(cx, |this, cx| {
                this.session_order = SessionOrder::from_value(&val);
                this.open_select = None;
                cx.notify();
            });
        },
    );

    let mut table = div()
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
            .py(px(7.5))
            .border_b_1()
            .border_color(palette.border_inner)
            .flex()
            .flex_row()
            .gap(gap)
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(div().flex_1().min_w_0().child("会话标题 / ID"))
            .child(column(model_width).child("主模型 / 来源"))
            .child(activity_col().child("最近活动"))
            .child(requests_col().child("请求明细"))
            .child(tokens_col().child(if compact {
                "Token / 缓存率"
            } else {
                "总 Token"
            }))
            .when(!compact, |row| row.child(cache_col().child("缓存率")))
            .child(cost_column(compact).child("等效费用")),
    );

    if visible_sessions.is_empty() {
        table = table.child(
            div()
                .p(px(18.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child(if query_lower.is_empty() {
                    "暂无会话记录"
                } else {
                    "没有匹配搜索关键词的会话"
                }),
        );
    } else {
        for (idx, s) in visible_sessions.iter().enumerate() {
            let sid = s.session_id.clone();
            let pid = s.provider;
            let is_expanded = view.providers_tab_provider == pid
                && view.expanded_session_id.as_deref() == Some(sid.as_str());
            let sid_click = sid.clone();
            let custom_title = s
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty() && *t != s.session_id.as_str());

            let full_title = match custom_title {
                Some(title) => format!("{title}\n{}", s.session_id),
                None => s.session_id.clone(),
            };
            let title_col = labeled_cell(("session-title", idx), full_title, pal)
                .flex_1()
                .min_w_0()
                .when_some(custom_title, |cell, title| {
                    cell.child(
                        cell_line()
                            .text_color(palette.text_primary)
                            .font_weight(FontWeight::MEDIUM)
                            .child(title.to_owned()),
                    )
                })
                .child(
                    cell_line()
                        .font_family(mono_font_family())
                        .text_color(palette.text_primary)
                        .when(custom_title.is_some(), |line| {
                            line.text_size(px(10.0)).text_color(palette.text_muted)
                        })
                        .child(s.session_id.clone()),
                );

            let model_col = labeled_cell(
                ("session-model", idx),
                format!("{}\n{}", s.primary_model, s.source),
                pal,
            )
            .w(px(model_width))
            .flex_shrink_0()
            .child(
                cell_line()
                    .font_family(mono_font_family())
                    .text_size(px(11.0))
                    .text_color(palette.text_secondary)
                    .child(s.primary_model.clone()),
            )
            .child(
                cell_line()
                    .text_size(px(10.0))
                    .text_color(palette.text_muted)
                    .child(s.source.clone()),
            );

            let cache = || {
                div()
                    .font_family(mono_font_family())
                    .text_color(palette.text_warn)
                    .when(compact, |el| el.text_size(px(10.0)))
                    .child(format!("{:.1}%", s.cache_hit_rate_pct))
            };

            table = table.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(palette.border_inner)
                    .bg(if is_expanded {
                        palette.bg_surface
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(move |st| st.bg(pal.bg_surface))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(gap)
                    .text_size(px(11.5))
                    .child(title_col)
                    .child(model_col)
                    .child(
                        activity_col()
                            .font_family(mono_font_family())
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child(format_month_day_time(s.last_at_ms)),
                    )
                    .child(
                        requests_col().flex().justify_end().child(
                            div()
                                .id(SharedString::from(format!("sess-req-btn-{idx}")))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if is_expanded {
                                    palette.brand_agy_border
                                } else {
                                    palette.border_subtle
                                })
                                .bg(if is_expanded {
                                    palette.brand_agy_soft
                                } else {
                                    palette.bg_surface
                                })
                                .cursor_pointer()
                                .hover(move |st| st.bg(pal.brand_agy_soft_hover))
                                .font_family(mono_font_family())
                                .text_size(px(11.0))
                                .text_color(if is_expanded {
                                    palette.brand_agy_text
                                } else {
                                    palette.text_primary
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_session_requests(pid, sid_click.clone(), cx);
                                }))
                                .child(format!(
                                    "{} {}",
                                    format_u64_commas(s.requests),
                                    if is_expanded { "▲" } else { "▼" }
                                )),
                        ),
                    )
                    .child(
                        tokens_col()
                            .flex()
                            .flex_col()
                            .items_end()
                            .font_family(mono_font_family())
                            .text_color(palette.text_primary)
                            .child(format_tokens(s.total_tokens, true))
                            .when(compact, |col| col.child(cache())),
                    )
                    .when(!compact, |row| row.child(cache_col().child(cache())))
                    .child(cost_column(compact).child(table_amount(
                        s.cost_usd, s.cost_cny, currency, compact, palette, false,
                    ))),
            );

            if is_expanded {
                table = table.child(render_session_request_details(view, pid, &sid, palette, cx));
            }
        }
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
                .w_full()
                .flex()
                .when(compact, |header| header.flex_col())
                .when(!compact, |header| {
                    header.flex_row().items_center().justify_between()
                })
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("会话消耗 Top 榜"),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(palette.text_muted)
                                .child("点击「请求明细」展开每次 API 调用的完整 Token 与 TPS"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .when(compact, |controls| controls.w_full())
                        .child(
                            div()
                                .when(compact, |input| input.flex_1().min_w_0())
                                .when(!compact, |input| input.w(px(240.0)))
                                .child(
                                    view.session_search_input
                                        .clone()
                                        .expect("providers tab initialized"),
                                ),
                        )
                        .child(order_select),
                ),
        )
        .child(table)
}

fn render_request_row(
    item: &quota_core::model::SessionRequestView,
    compact: bool,
    palette: &ThemePalette,
) -> gpui::Div {
    if compact {
        return div()
            .w_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.0))
            .px(px(10.0))
            .border_b_1()
            .border_color(palette.border_inner)
            .text_size(px(11.0))
            .text_color(palette.text_secondary)
            .child(
                div()
                    .text_color(palette.text_primary)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(format!(
                        "{}   {} · {}   {} t/s",
                        format_month_day_time_sec(item.timestamp_ms),
                        item.model,
                        tier_label(item.service_tier),
                        format_tps(item.tps)
                    )),
            )
            .child(format!(
                "输入 {} · 未缓存 {}    缓存率 {:.0}% · 读 {} / 写 {}",
                format_tokens(item.total_input_tokens, true),
                format_tokens(item.uncached_input_tokens, true),
                item.cache_hit_rate_pct,
                format_tokens(item.cache_read_tokens, true),
                format_tokens(item.cache_write_tokens, true)
            ))
            .child(format!(
                "输出 {} · 推理 {}    耗时 {} · 输出耗时 {}",
                format_tokens(item.output_tokens, true),
                format_tokens(item.reasoning_tokens, true),
                format_duration_ms(item.duration_ms),
                format_duration_ms(item.output_duration_ms)
            ));
    }
    div()
        .whitespace_nowrap()
        .w_full()
        .px(px(10.0))
        .py(px(5.5))
        .border_b_1()
        .border_color(palette.border_inner)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .font_family(mono_font_family())
        .text_size(px(10.5))
        .child(
            div()
                .w(px(128.0))
                .text_color(palette.text_secondary)
                .child(format_month_day_time_sec(item.timestamp_ms)),
        )
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(palette.text_primary)
                .child(format!(
                    "{} · {}",
                    item.model,
                    tier_label(item.service_tier)
                )),
        )
        .child(
            div()
                .w(px(118.0))
                .text_right()
                .text_color(palette.text_primary)
                .child(format!(
                    "{} / {}",
                    format_tokens(item.total_input_tokens, true),
                    format_tokens(item.uncached_input_tokens, true)
                )),
        )
        .child(
            div()
                .w(px(124.0))
                .text_right()
                .text_color(palette.text_warn)
                .child(format!(
                    "{:.0}% · {}/{}",
                    item.cache_hit_rate_pct,
                    format_tokens(item.cache_read_tokens, true),
                    format_tokens(item.cache_write_tokens, true)
                )),
        )
        .child(
            div()
                .w(px(104.0))
                .text_right()
                .text_color(palette.text_primary)
                .child(format!(
                    "{} / {}",
                    format_tokens(item.output_tokens, true),
                    format_tokens(item.reasoning_tokens, true)
                )),
        )
        .child(
            div()
                .w(px(112.0))
                .text_right()
                .text_color(palette.text_secondary)
                .child(format!(
                    "{} / {}",
                    format_duration_ms(item.duration_ms),
                    format_duration_ms(item.output_duration_ms)
                )),
        )
        .child(
            div()
                .w(px(72.0))
                .text_right()
                .text_color(palette.text_info)
                .child(format!("{} t/s", format_tps(item.tps))),
        )
}

fn render_session_request_details(
    view: &MainPanelView,
    provider: ProviderId,
    session_id: &str,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let page_result = view.store.read(cx).session_page.clone();
    let page_num = view.session_page_index + 1;

    let mut drawer = div()
        .w_full()
        .bg(palette.bg_elevated)
        .border_b_1()
        .border_color(palette.border_inner)
        .px(px(14.0))
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0));

    match page_result {
        None => {
            drawer = drawer.child(
                div()
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(palette.text_secondary)
                    .child("正在加载单次请求明细…"),
            );
        }
        Some(Err(err)) => {
            let sid = session_id.to_owned();
            drawer = drawer.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(palette.text_danger)
                            .child(format!("加载请求明细失败：{err}")),
                    )
                    .child(
                        div()
                            .id("sess-req-retry")
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_card)
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.bg_surface_hover))
                            .text_size(px(11.5))
                            .text_color(palette.text_primary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.fetch_current_session_page(provider, sid.clone(), cx);
                            }))
                            .child("重试"),
                    ),
            );
        }
        Some(Ok(page)) => {
            let compact = view.compact;
            let mut rtable = div()
                .w_full()
                .min_w(px(if compact { 560.0 } else { 860.0 }))
                .flex_shrink_0()
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.border_inner)
                .overflow_hidden()
                .flex()
                .flex_col();

            if !compact {
                rtable = rtable.child(
                    div()
                        .w_full()
                        .bg(palette.bg_surface)
                        .px(px(10.0))
                        .py(px(5.0))
                        .border_b_1()
                        .border_color(palette.border_inner)
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .child(div().w(px(128.0)).child("记录时间"))
                        .child(div().flex_1().child("模型 / 档位"))
                        .child(div().w(px(118.0)).text_right().child("总输入 / 未缓存"))
                        .child(div().w(px(124.0)).text_right().child("缓存率 / 读 / 写"))
                        .child(div().w(px(104.0)).text_right().child("输出 / 推理"))
                        .child(div().w(px(112.0)).text_right().child("耗时 / 输出耗时"))
                        .child(div().w(px(72.0)).text_right().child("输出 TPS")),
                );
            }
            if page.items.is_empty() {
                rtable = rtable.child(
                    div()
                        .p(px(12.0))
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child("该页暂无请求明细"),
                );
            } else {
                let data = page.clone();
                let row_height = if compact { 72.0 } else { 32.0 };
                let height = (page.items.len() as f32 * row_height).min(360.0);
                let list = gpui::uniform_list(
                    SharedString::from(format!("requests-{session_id}-{page_num}")),
                    data.items.len(),
                    move |range, _, _| {
                        let palette = &pal;
                        range
                            .map(|idx| {
                                let item = &data.items[idx];
                                render_request_row(item, compact, palette).h(px(row_height))
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .w_full()
                .h(px(height))
                .flex_shrink_0();
                rtable = rtable.child(list);
            }

            let has_prev = view.session_page_index > 0;
            let next_cursor = page.next_cursor.clone();
            let has_next = next_cursor.is_some();
            let sid_prev = session_id.to_owned();
            let sid_next = session_id.to_owned();

            let pager = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(11.0))
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_color(palette.text_muted)
                        .child(format!(
                            "第 {page_num} 页 · 当前展示 {} 条",
                            page.items.len()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("sess-page-prev")
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(palette.border_subtle)
                                .bg(palette.bg_card)
                                .when(has_prev, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(pal.bg_surface_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if this.session_page_index > 0 {
                                                this.session_page_index -= 1;
                                                this.fetch_current_session_page(
                                                    provider,
                                                    sid_prev.clone(),
                                                    cx,
                                                );
                                            }
                                        }))
                                })
                                .when(!has_prev, |el| el.opacity(0.45))
                                .text_color(palette.text_primary)
                                .child("上一页"),
                        )
                        .child(
                            div()
                                .id("sess-page-next")
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(palette.border_subtle)
                                .bg(palette.bg_card)
                                .when(has_next, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(pal.bg_surface_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(cursor) = &next_cursor {
                                                let next_idx = this.session_page_index + 1;
                                                if this.session_page_cursors.len() <= next_idx {
                                                    this.session_page_cursors
                                                        .push(Some(cursor.clone()));
                                                } else {
                                                    this.session_page_cursors[next_idx] =
                                                        Some(cursor.clone());
                                                }
                                                this.session_page_index = next_idx;
                                                this.fetch_current_session_page(
                                                    provider,
                                                    sid_next.clone(),
                                                    cx,
                                                );
                                            }
                                        }))
                                })
                                .when(!has_next, |el| el.opacity(0.45))
                                .text_color(palette.text_primary)
                                .child("下一页"),
                        ),
                );

            drawer = drawer
                .child(
                    div()
                        .id("session-requests-x")
                        .w_full()
                        .overflow_x_scroll()
                        .child(rtable),
                )
                .child(pager);
        }
    }

    drawer
}

impl MainPanelView {
    pub fn refresh_open_session(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        if !store.main_panel_visible || self.active_tab != super::PanelTab::Providers {
            return;
        }
        let Some(id) = self.expanded_session_id.clone() else {
            return;
        };
        let Some(snapshot) = &store.snapshot else {
            return;
        };
        if self.session_revision == Some(snapshot.dashboard.revision) {
            return;
        }
        if !snapshot
            .dashboard
            .providers
            .iter()
            .any(|p| p.enabled && p.provider == self.providers_tab_provider)
        {
            self.expanded_session_id = None;
            self.session_revision = None;
            return;
        }
        self.fetch_current_session_page(self.providers_tab_provider, id, cx);
    }

    pub fn toggle_session_requests(
        &mut self,
        provider: ProviderId,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.expanded_session_id.as_deref() == Some(session_id.as_str()) {
            self.expanded_session_id = None;
            self.session_revision = None;
            cx.notify();
            return;
        }
        self.providers_tab_provider = provider;
        self.expanded_session_id = Some(session_id.clone());
        self.session_page_cursors = vec![None];
        self.session_page_index = 0;
        self.fetch_current_session_page(provider, session_id, cx);
    }

    pub fn fetch_current_session_page(
        &mut self,
        provider: ProviderId,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let cursor = self
            .session_page_cursors
            .get(self.session_page_index)
            .cloned()
            .flatten()
            .and_then(|raw| SessionRequestCursor::try_from(raw).ok());
        let request_id = self.store.update(cx, |s, _| s.alloc_request_id());
        self.session_revision = self
            .store
            .read(cx)
            .snapshot
            .as_ref()
            .map(|snap| snap.dashboard.revision);
        self.store.read(cx).send(HostCommand::LoadSessionRequests {
            request_id,
            query: SessionRequestsQuery {
                provider,
                session_id,
                before: cursor,
            },
        });
        cx.notify();
    }
}

fn filter_and_sort_sessions<'a>(
    provider: &'a ProviderView,
    order: SessionOrder,
    query_lower: &str,
) -> Vec<&'a SessionSummaryView> {
    if query_lower.is_empty() {
        let list = match order {
            SessionOrder::Cost => &provider.sessions,
            SessionOrder::Tokens => &provider.sessions_by_tokens,
            SessionOrder::Recent => &provider.sessions_by_time,
        };
        return list.iter().take(20).collect();
    }

    let mut seen = HashSet::new();
    let mut pool: Vec<&SessionSummaryView> = Vec::new();
    for s in provider
        .sessions
        .iter()
        .chain(&provider.sessions_by_tokens)
        .chain(&provider.sessions_by_time)
    {
        if !seen.insert(s.session_id.as_str()) {
            continue;
        }
        let hit = s.session_id.to_ascii_lowercase().contains(query_lower)
            || s.primary_model.to_ascii_lowercase().contains(query_lower)
            || s.source.to_ascii_lowercase().contains(query_lower)
            || s.title
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(query_lower));
        if hit {
            pool.push(s);
        }
    }

    match order {
        SessionOrder::Cost => pool.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd)),
        SessionOrder::Tokens => pool.sort_by_key(|s| std::cmp::Reverse(s.total_tokens)),
        SessionOrder::Recent => pool.sort_by_key(|s| std::cmp::Reverse(s.last_at_ms)),
    }
    pool.truncate(20);
    pool
}

fn pricing_source_colors(source: &str, palette: &ThemePalette) -> (gpui::Hsla, gpui::Hsla) {
    match source {
        "override" | "override-file" => (palette.brand_agy_soft, palette.brand_agy_text),
        "fetched" => (palette.good_soft_bg, palette.text_good),
        "estimated" | "unpriced" => (palette.warn_soft_bg, palette.text_warn),
        _ => (palette.bg_surface, palette.text_secondary),
    }
}
