use gpui::{div, prelude::*, px, relative, FontWeight, Hsla, Pixels};
use quota_core::model::{CurrencyMode, FreshnessState, ProviderId, ProviderView, QuotaCardView};

use crate::assets::{ANTIGRAVITY_LOGO_PATH, CODEX_LOGO_PATH};
use crate::format::{
    effective_freshness, forecast_label, format_cny, format_countdown, format_money,
    format_reset_clock, format_usd, seconds_until,
};
use crate::theme::{mono_font_family, ThemePalette};

pub fn provider_logo_path(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Antigravity => ANTIGRAVITY_LOGO_PATH,
        ProviderId::Codex => CODEX_LOGO_PATH,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_money_inline(
    usd: Option<f64>,
    cny: Option<f64>,
    currency: CurrencyMode,
    primary_size: Pixels,
    secondary_size: Pixels,
    weight: FontWeight,
    primary_color: Hsla,
    secondary_color: Hsla,
) -> gpui::Div {
    let mut row = div()
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(4.0))
        .font_family(mono_font_family());
    match currency {
        CurrencyMode::Both => {
            row = row
                .child(
                    div()
                        .text_size(primary_size)
                        .font_weight(weight)
                        .text_color(primary_color)
                        .child(format_usd(usd)),
                )
                .child(
                    div()
                        .text_size(secondary_size)
                        .text_color(secondary_color)
                        .child(format!(
                            "({})",
                            format_cny(cny.or_else(|| usd.map(|u| u * 7.25)))
                        )),
                );
        }
        CurrencyMode::Usd | CurrencyMode::Cny => {
            row = row.child(
                div()
                    .text_size(primary_size)
                    .font_weight(weight)
                    .text_color(primary_color)
                    .child(format_money(usd, cny, currency)),
            );
        }
    }
    row
}

pub fn render_account_quotas(
    provider: &ProviderView,
    now_ms: i64,
    palette: &ThemePalette,
    gap: Pixels,
) -> gpui::Div {
    let mut row = div().w_full().flex().flex_row().gap(gap);
    if !provider.weekly_quota_only {
        row = row.child(render_quota_card(
            "5 小时额度",
            provider.five_hour_quota.as_ref(),
            now_ms,
            palette,
        ));
    }
    row.child(render_quota_card(
        "周额度",
        provider.weekly_quota.as_ref(),
        now_ms,
        palette,
    ))
}

fn render_quota_card(
    title: &'static str,
    card: Option<&QuotaCardView>,
    now_ms: i64,
    palette: &ThemePalette,
) -> gpui::Div {
    let Some(card) = card.filter(|c| !c.disabled) else {
        let disabled = card.is_some_and(|c| c.disabled);
        return div()
            .flex_1()
            .min_w_0()
            .rounded(px(8.0))
            .border_1()
            .border_color(palette.border_inner)
            .bg(palette.bg_surface)
            .px(px(10.0))
            .py(px(5.0))
            .flex()
            .flex_col()
            .gap(px(3.5))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .child(title),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(13.0))
                            .text_color(palette.text_muted)
                            .child("—"),
                    ),
            )
            .child(
                div()
                    .h(px(6.0))
                    .w_full()
                    .rounded_full()
                    .bg(palette.bg_track),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(palette.text_secondary)
                    .child(if disabled {
                        "额度窗口未启用"
                    } else {
                        "暂无本地快照"
                    }),
            );
    };

    let effective = effective_freshness(card, now_ms);
    let expired = effective == FreshnessState::Expired;
    let old = expired || effective == FreshnessState::Stale;
    let badge = if expired {
        Some("旧窗口")
    } else if old {
        Some("旧快照")
    } else if card.is_estimated {
        Some("预算估算")
    } else {
        None
    };

    let pct = card.remaining_percent;
    let bar_frac = pct.map_or(0.0, |v| (v / 100.0).clamp(0.0, 1.0) as f32);
    let reset_text = if expired {
        "已重置 · 待新快照".to_string()
    } else {
        format_countdown(seconds_until(card.reset_at_ms, now_ms))
    };
    let reset_clock = if expired {
        String::new()
    } else {
        format_reset_clock(card.reset_at_ms)
    };
    let forecast = if old { None } else { forecast_label(card) };

    let mut top_left = div()
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(title),
        );
    if let Some(badge_text) = badge {
        top_left = top_left.child(
            div()
                .flex_shrink_0()
                .rounded(px(4.0))
                .bg(palette.warn_soft_bg)
                .px(px(4.0))
                .text_size(px(10.0))
                .text_color(palette.text_warn)
                .child(badge_text),
        );
    }

    let mut reset_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .font_family(mono_font_family())
        .text_size(px(11.0))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(palette.text_secondary)
                .child(format!("◷ {reset_text}")),
        );
    if !reset_clock.is_empty() {
        reset_row = reset_row.child(
            div()
                .flex_shrink_0()
                .text_color(palette.text_muted)
                .child(reset_clock),
        );
    }

    let mut box_el = div()
        .flex_1()
        .min_w_0()
        .rounded(px(8.0))
        .border_1()
        .border_color(palette.border_inner)
        .bg(palette.bg_surface)
        .px(px(10.0))
        .py(px(5.0))
        .flex()
        .flex_col()
        .gap(px(3.5))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(4.0))
                .child(top_left)
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono_font_family())
                        .text_size(px(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.quota_text_color(card, effective))
                        .child(match pct {
                            Some(v) => format!("{v:.1}%"),
                            None => "—".to_string(),
                        }),
                ),
        )
        .child(
            div()
                .h(px(6.0))
                .w_full()
                .rounded_full()
                .bg(palette.bg_track)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(bar_frac))
                        .rounded_full()
                        .bg(palette.quota_bar_fill(card, effective)),
                ),
        )
        .child(reset_row);

    if let Some(fc) = forecast {
        box_el = box_el.child(
            div()
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(mono_font_family())
                .text_size(px(11.0))
                .text_color(palette.forecast_text_color(card, now_ms))
                .child(fc),
        );
    }

    box_el
}
