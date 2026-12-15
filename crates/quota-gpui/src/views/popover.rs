use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use chrono::Utc;
use gpui::{
    canvas, div, img, prelude::*, px, relative, rgba, AnyElement, Context, Entity, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseButton, ObjectFit, SharedString, Window,
};
use quota_core::model::{
    CurrencyMode, FreshnessState, ModelBreakdownView, ProviderId, ProviderView, ServiceTier,
    ThrottleStatus,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::assets::embedded_image;
use crate::format::{
    currency_short_label, format_money, format_signed_pct, format_time_clock, format_tokens,
    format_tps, format_usd, freshness_label, is_old_tps, next_currency, throttle_label, tier_label,
};
use crate::platform::{POPOVER_MAX_HEIGHT, POPOVER_MIN_HEIGHT};
use crate::state::{HostCommand, Preference, QuotaStore};
use crate::theme::{mono_font_family, ui_font_family, ResolvedTheme, ThemePalette};
use crate::views::components::quota_card::{
    provider_logo_path, render_account_quotas, render_money_inline,
};
use crate::views::components::select::render_tier_select;
use crate::views::sparkline::render_sparkline;

const DEFAULT_TIERS: &[ServiceTier] = &[
    ServiceTier::Standard,
    ServiceTier::Fast,
    ServiceTier::Ultrafast,
];

#[derive(Default)]
struct ProviderUiState {
    selected_model_id: Option<String>,
    selected_tier: Option<ServiceTier>,
    expanded: bool,
}

#[derive(Default)]
struct PopoverSectionHeights {
    header: Cell<f32>,
    content: Cell<f32>,
    footer: Cell<f32>,
    last_reported: Cell<f32>,
}

pub struct PopoverView {
    store: Entity<QuotaStore>,
    focus_handle: FocusHandle,
    provider_ui: HashMap<ProviderId, ProviderUiState>,
    tier_menu_open: bool,
    last_window_hovered: bool,
    heights: Rc<PopoverSectionHeights>,
    body_scroll: gpui::ScrollHandle,
}

impl PopoverView {
    pub fn new(store: Entity<QuotaStore>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this, store, cx| {
            if store.read(cx).popover_visible {
                cx.notify();
            } else {
                this.tier_menu_open = false;
            }
        })
        .detach();
        let focus_handle = cx.focus_handle();
        Self {
            store,
            focus_handle,
            provider_ui: HashMap::new(),
            tier_menu_open: false,
            last_window_hovered: false,
            heights: Rc::new(PopoverSectionHeights::default()),
            body_scroll: gpui::ScrollHandle::new(),
        }
    }

    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_window_hovered = false;
        let focus_for_act = self.focus_handle.clone();
        cx.observe_window_activation(window, move |this, window, cx| {
            let active = window.is_window_active();
            if active {
                window.focus(&focus_for_act);
            }
            let should_hide = this.store.update(cx, |store, cx| {
                let was_focused = store.popover_focused;
                store.popover_focused = active;
                cx.notify();
                !active && was_focused && store.popover_visible
            });
            if should_hide {
                this.store.read(cx).send(HostCommand::HidePopover);
            }
        })
        .detach();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("escape") {
            if self.tier_menu_open {
                self.close_tier_menu(cx);
            } else {
                self.store.read(cx).send(HostCommand::HidePopover);
            }
        } else if key.eq_ignore_ascii_case("r")
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
        {
            self.store.read(cx).send(HostCommand::ForceRefresh);
        }
    }

    fn cycle_currency(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            let current = store.active_currency();
            store.currency_override = Some(next_currency(current));
            cx.notify();
        });
    }

    fn toggle_expand(&mut self, provider: ProviderId, cx: &mut Context<Self>) {
        let entry = self.provider_ui.entry(provider).or_default();
        entry.expanded = !entry.expanded;
        let any_expanded = self.provider_ui.values().any(|s| s.expanded);
        self.store.update(cx, |store, _| {
            store.popover_any_expanded = any_expanded;
        });
        cx.notify();
    }

    fn cycle_model(
        &mut self,
        provider: ProviderId,
        unique_ids: &[String],
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        if unique_ids.len() <= 1 {
            return;
        }
        let entry = self.provider_ui.entry(provider).or_default();
        let cur = entry
            .selected_model_id
            .as_deref()
            .and_then(|id| unique_ids.iter().position(|candidate| candidate == id))
            .unwrap_or(0);
        let len = unique_ids.len() as isize;
        let next = ((cur as isize + delta).rem_euclid(len)) as usize;
        entry.selected_model_id = Some(unique_ids[next].clone());
        cx.notify();
    }

    fn close_tier_menu(&mut self, cx: &mut Context<Self>) {
        if self.tier_menu_open {
            self.tier_menu_open = false;
            cx.notify();
        }
    }
}

impl Focusable for PopoverView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PopoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let popover_visible = self.store.read(cx).popover_visible;
        let win_hovered = popover_visible && crate::platform::window_hovered(window);
        if win_hovered != self.last_window_hovered {
            self.last_window_hovered = win_hovered;
            self.store
                .read(cx)
                .send(HostCommand::SetPopoverHovered(win_hovered));
        }

        let store = self.store.read(cx);
        let theme_kind = ResolvedTheme::resolve(&store.config.desktop.theme, window.appearance());
        let palette = ThemePalette::for_theme(theme_kind);
        let currency = store.active_currency();
        let refreshing = store.refreshing;
        let last_error = store
            .save_error
            .clone()
            .or_else(|| store.web_error.clone())
            .or_else(|| store.last_error.clone());
        let snapshot = store.snapshot.clone();
        let vm = snapshot
            .as_ref()
            .map(|snapshot| snapshot.dashboard.as_ref());
        let now_ms = Utc::now().timestamp_millis();
        let store_for_focus = self.store.clone();
        let store_for_refresh = self.store.clone();
        let store_for_theme = self.store.clone();
        let tx_resize = store.tx.clone();
        let heights_header = Rc::clone(&self.heights);
        let heights_content = Rc::clone(&self.heights);
        let heights_footer = Rc::clone(&self.heights);

        let providers = vm
            .into_iter()
            .flat_map(|d| &d.providers)
            .filter(|p| p.enabled);
        let has_providers = providers.clone().next().is_some();

        // Header
        let mut header_left = div().flex().flex_col().min_w_0().flex_1().gap(px(2.0));
        let mut title_row = div().flex().flex_row().items_center().gap(px(6.0)).child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child("本周期用量估值"),
        );
        if let Some(roi) = vm.and_then(|d| d.combined.roi_multiplier) {
            let paid_back = roi >= 1.0;
            title_row = title_row.child(
                div()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if paid_back {
                        palette.good_soft_border
                    } else {
                        palette.border_inner
                    })
                    .bg(if paid_back {
                        palette.good_soft_bg
                    } else {
                        palette.bg_surface
                    })
                    .px(px(6.0))
                    .py(px(1.5))
                    .font_family(mono_font_family())
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if paid_back {
                        palette.text_good
                    } else {
                        palette.text_secondary
                    })
                    .child(format!("回本 {roi:.1}×")),
            );
        }
        header_left = header_left.child(title_row);

        let total_cost_row = if let Some(d) = vm {
            render_money_inline(
                Some(d.combined.weekly_cost_usd),
                Some(d.combined.weekly_cost_cny),
                currency,
                px(18.0),
                px(13.0),
                FontWeight::BOLD,
                palette.text_primary,
                palette.text_secondary,
            )
        } else {
            div()
                .font_family(mono_font_family())
                .text_size(px(18.0))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_muted)
                .child("—")
        };
        header_left = header_left.child(total_cost_row);

        let btn_base = |id: &'static str, pal: ThemePalette| {
            div()
                .id(id)
                .h(px(26.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(pal.border_subtle)
                .bg(pal.bg_card)
                .hover(move |s| s.bg(pal.bg_surface_hover).border_color(pal.border_strong))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text_primary)
        };

        let header_actions = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(px(5.0))
            .child(
                btn_base("btn-currency", palette)
                    .font_family(mono_font_family())
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_currency(cx)))
                    .child(currency_short_label(currency)),
            )
            .child(
                btn_base("btn-theme", palette)
                    .on_click(move |_, _, cx| {
                        store_for_theme
                            .read(cx)
                            .send(HostCommand::ChangePreference(Preference::CycleTheme));
                    })
                    .child(if palette.is_light { "浅色" } else { "深色" }),
            )
            .child(
                btn_base("btn-refresh", palette)
                    .on_click(move |_, _, cx| {
                        store_for_refresh.read(cx).send(HostCommand::ForceRefresh);
                    })
                    .child(if refreshing { "刷新中" } else { "刷新" }),
            )
            .when(crate::WITH_PANELS, |actions| {
                let store_for_panel = self.store.clone();
                actions.child(
                    btn_base("btn-panel", palette)
                        .on_click(move |_, _, cx| {
                            store_for_panel.read(cx).send(HostCommand::OpenMainPanel);
                        })
                        .child("面板 ↗"),
                )
            });

        let mut header = div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(4.0))
            .px(px(14.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(measure_section_height(heights_header, 0, None))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(8.0))
                    .child(header_left)
                    .child(header_actions),
            );

        if has_providers {
            let mut summary_strip = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_x(px(14.0))
                .gap_y(px(2.0));
            for p in providers.clone() {
                let logo = provider_logo_path(p.provider);
                summary_strip = summary_strip.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.5))
                        .child(
                            img(embedded_image(logo))
                                .size(px(16.0))
                                .flex_shrink_0()
                                .object_fit(ObjectFit::Contain),
                        )
                        .child(
                            div()
                                .text_color(palette.text_secondary)
                                .child(p.display_name.clone()),
                        )
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(format_money(
                                    Some(p.windows.this_week.total_cost_usd),
                                    Some(p.windows.this_week.total_cost_cny),
                                    currency,
                                )),
                        ),
                );
            }
            header = header.child(summary_strip);
        }

        // Body: wrap flex-col stack inside an overflow_y_scroll container so cards never squash.
        let mut cards_stack = div()
            .relative()
            .w_full()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(measure_section_height(heights_content, 1, None));

        if vm.is_none() {
            cards_stack = cards_stack.child(
                div()
                    .w_full()
                    .h(px(90.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(palette.text_secondary)
                    .child(if let Some(err) = &last_error {
                        format!("读取本地快照失败：{err}")
                    } else {
                        "正在读取本地快照…".to_string()
                    }),
            );
        } else if !has_providers {
            cards_stack = cards_stack.child(
                div()
                    .w_full()
                    .h(px(90.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(palette.text_secondary)
                    .child("未启用统计平台"),
            );
        } else {
            for provider in providers {
                cards_stack = cards_stack
                    .child(self.render_provider_card(provider, currency, now_ms, &palette, cx));
            }
        }

        let cards_col = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id("popover-scroll-body")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.body_scroll)
                    .child(cards_stack),
            )
            .child(scroll_indicator(
                self.body_scroll.clone(),
                palette.text_muted,
            ));

        // Footer
        let status_text = if let Some(err) = &last_error {
            format!("操作失败 · {err}")
        } else if let Some(d) = vm {
            if has_providers {
                format!("GPUI 原生只读 · {}", format_time_clock(d.generated_at_ms))
            } else {
                "GPUI 本地只读".to_string()
            }
        } else {
            "GPUI 本地只读".to_string()
        };

        let footer = div()
            .relative()
            .w_full()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(14.0))
            .py(px(5.0))
            .border_t_1()
            .border_color(palette.border_subtle)
            .text_size(px(11.0))
            .child(measure_section_height(heights_footer, 2, Some(tx_resize)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family(mono_font_family())
                    .text_color(palette.text_secondary)
                    .child(status_text),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(palette.text_muted)
                    .child("R 刷新 · Esc 关闭"),
            );

        div()
            .id("ai-quota-popover-root")
            .when(cfg!(target_os = "macos"), |root| {
                root.child(crate::platform::hover_events(win_hovered))
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(0x00000000))
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_click(cx.listener(|this, _, _, cx| this.close_tier_menu(cx)))
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                // Promote hover preview to focused popover outside the GPUI borrow.
                store_for_focus.read(cx).send(HostCommand::FocusPopover);
            })
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(12.0))
                    .bg(palette.bg_popover)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(header)
                    .child(cards_col)
                    .child(footer),
            )
    }
}

// Paint from the scroll handle after layout so the indicator follows both
// scrolling and the window's automatic height changes without another timer.
fn scroll_indicator(scroll: gpui::ScrollHandle, mut color: gpui::Hsla) -> impl IntoElement {
    color.a *= 0.68;
    canvas(
        |_, _, _| (),
        move |mut bounds, (), window, _| {
            let overflow: f32 = scroll.max_offset().height.into();
            let viewport: f32 = bounds.size.height.into();
            let track = viewport - 8.0;
            if overflow <= 1.0 || track <= 0.0 {
                return;
            }
            let height = (track * viewport / (viewport + overflow))
                .max(24.0)
                .min(track);
            let offset: f32 = scroll.offset().y.into();
            let progress = (-offset / overflow).clamp(0.0, 1.0);
            bounds.origin.y += px(4.0 + (track - height) * progress);
            bounds.size.height = px(height);
            window.paint_quad(gpui::fill(bounds, color).corner_radii(px(1.5)));
        },
    )
    .absolute()
    .right(px(4.0))
    .top(px(0.0))
    .h_full()
    .w(px(3.0))
}

impl PopoverView {
    fn render_provider_card(
        &self,
        provider: &ProviderView,
        currency: CurrencyMode,
        now_ms: i64,
        palette: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ui = self.provider_ui.get(&provider.provider);
        let expanded = ui.is_some_and(|s| s.expanded);
        let codex = provider.provider == ProviderId::Codex;
        let rolling = provider.models_this_week.is_empty();
        let models = if rolling {
            &provider.models_rolling_7d
        } else {
            &provider.models_this_week
        };

        let mut unique_ids: Vec<String> = Vec::new();
        for m in models {
            if !unique_ids.contains(&m.model_id) {
                unique_ids.push(m.model_id.clone());
            }
        }
        let active_idx = ui
            .and_then(|s| s.selected_model_id.as_deref())
            .and_then(|id| unique_ids.iter().position(|candidate| candidate == id))
            .unwrap_or(0);
        let active_id = unique_ids.get(active_idx).cloned();
        let model_rows: Vec<&ModelBreakdownView> = active_id
            .as_deref()
            .map(|id| models.iter().filter(|m| m.model_id == id).collect())
            .unwrap_or_default();

        let shown_tier = ui
            .and_then(|s| s.selected_tier)
            .or_else(|| model_rows.first().map(|m| m.service_tier))
            .unwrap_or(ServiceTier::Standard);
        let active: Option<&ModelBreakdownView> = if codex {
            model_rows
                .iter()
                .copied()
                .find(|m| m.service_tier == shown_tier)
        } else {
            model_rows.first().copied()
        };

        let mut tiers: Vec<ServiceTier> = DEFAULT_TIERS.to_vec();
        for row in &model_rows {
            if !tiers.contains(&row.service_tier) {
                tiers.push(row.service_tier);
            }
        }
        if !tiers.contains(&shown_tier) {
            tiers.push(shown_tier);
        }

        let primary_fallback = unique_ids.is_empty();
        let capacity = &provider.capacity;
        let radar = &provider.anti_nerf;
        let throttle = &provider.anti_throttle;

        let last_tps = active
            .and_then(|a| a.stats.last_tps)
            .or(if primary_fallback {
                throttle.last_tps
            } else {
                None
            });
        let mean_tps = active
            .and_then(|a| a.stats.avg_tps)
            .or(if primary_fallback {
                throttle.cycle_mean_tps
            } else {
                None
            });
        let last_at = active
            .and_then(|a| a.stats.last_tps_at_ms)
            .or(if primary_fallback {
                throttle.last_tps_at_ms
            } else {
                None
            });
        let stale_tps = last_tps.is_some()
            && (is_old_tps(last_at, now_ms) || (primary_fallback && throttle.last_tps_is_stale));
        let speed_status = if stale_tps {
            ThrottleStatus::NoData
        } else {
            active
                .map(|a| a.throttle_status)
                .unwrap_or(if primary_fallback {
                    throttle.status
                } else {
                    ThrottleStatus::NoData
                })
        };
        let speed_label = if stale_tps {
            "旧样本"
        } else {
            throttle_label(speed_status)
        };
        let (speed_bg, speed_border, speed_fg) = palette.throttle_colors(speed_status, stale_tps);

        let sample_count = active
            .map(|a| a.stats.timed_requests)
            .unwrap_or(if primary_fallback {
                throttle.timed_samples
            } else {
                0
            });
        let request_count = active
            .map(|a| a.stats.requests)
            .unwrap_or(if primary_fallback {
                throttle.total_requests
            } else {
                0
            });
        let input_tokens = active
            .map(|a| a.stats.total_input_tokens)
            .or(if primary_fallback {
                Some(capacity.used_input_tokens)
            } else {
                None
            });
        let cache_rate = active
            .map(|a| a.stats.cache_hit_rate_pct)
            .or(if primary_fallback {
                Some(capacity.cache_hit_rate_pct)
            } else {
                None
            });

        let spark_samples =
            active
                .map(|a| a.recent_sparkline.as_slice())
                .unwrap_or(if primary_fallback {
                    throttle.recent_sparkline.as_slice()
                } else {
                    &[]
                });
        let spark_baseline = active
            .and_then(|a| a.baseline_7d_tps)
            .or(if primary_fallback {
                throttle.baseline_7d_tps
            } else {
                None
            });

        let capacity_headline = match capacity.inferred_full_week_input_tokens {
            None => "平台 待校准".to_string(),
            Some(full) => {
                let rem = capacity
                    .inferred_remaining_input_tokens
                    .map(|v| format_tokens(v, true))
                    .unwrap_or_else(|| "—".to_string());
                format!("平台 满周≈{} · 剩≈{}", format_tokens(full, true), rem)
            }
        };
        let input_prefix = if primary_fallback {
            "平台输入"
        } else if rolling {
            "近7日输入"
        } else {
            "本周输入"
        };
        let capacity_sub = format!(
            "{input_prefix} {} · 缓存 {}",
            input_tokens
                .map(|v| format_tokens(v, true))
                .unwrap_or_else(|| "—".to_string()),
            cache_rate
                .map(|v| format!("{v:.1}%"))
                .unwrap_or_else(|| "—".to_string())
        );

        let (nerf_bg, nerf_border, nerf_fg) = palette.anti_nerf_colors(radar.status);
        let nerf_delta_label = match radar.delta_vs_baseline_pct {
            None => "基线建档中".to_string(),
            Some(v) => format!("近4周 {}", format_signed_pct(Some(v))),
        };

        let pid = provider.provider;
        let pal_copy = *palette;

        // Card header
        let mut title_bar = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0));

        let mut left_identity = div()
            .flex()
            .flex_row()
            .items_center()
            .min_w_0()
            .gap(px(6.0))
            .child(
                img(embedded_image(provider_logo_path(pid)))
                    .size(px(20.0))
                    .flex_shrink_0()
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(provider.display_name.clone()),
            );

        if let Some(plan) = &provider.plan_tier {
            left_identity = left_identity.child(
                div()
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(palette.border_inner)
                    .bg(palette.bg_surface)
                    .px(px(5.0))
                    .py(px(1.5))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .child(plan.to_ascii_uppercase()),
            );
        }

        let expand_btn_id = SharedString::from(format!("expand-{pid:?}"));
        title_bar = title_bar.child(left_identity).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.freshness_color(provider.freshness))
                        .child(freshness_label(provider.freshness)),
                )
                .child(
                    div()
                        .id(expand_btn_id)
                        .rounded(px(6.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .cursor_pointer()
                        .hover(move |s| {
                            s.bg(pal_copy.bg_surface_hover)
                                .text_color(pal_copy.text_primary)
                        })
                        .text_size(px(11.5))
                        .text_color(palette.text_secondary)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_expand(pid, cx)))
                        .child(if expanded { "收起 ▲" } else { "明细 ▼" }),
                ),
        );

        let quota_grid = render_account_quotas(provider, now_ms, palette, px(8.0));

        // Model selector + Codex service tier
        let model_display = model_rows
            .first()
            .map(|m| m.display_name.clone())
            .or_else(|| {
                (!throttle.primary_model.is_empty()).then(|| throttle.primary_model.clone())
            })
            .unwrap_or_else(|| "暂无记录".to_string());

        let mut model_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(2.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.5))
                    .text_color(palette.text_secondary)
                    .child("模型"),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(model_display),
            );

        if unique_ids.len() > 1 {
            let ids_prev = unique_ids.clone();
            let ids_next = unique_ids.clone();
            model_row = model_row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(2.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("prev-model-{pid:?}")))
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal_copy.bg_surface_hover))
                            .text_size(px(11.0))
                            .text_color(palette.text_secondary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cycle_model(pid, &ids_prev, -1, cx);
                            }))
                            .child("‹"),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(10.5))
                            .text_color(palette.text_secondary)
                            .child(format!("{}/{}", active_idx + 1, unique_ids.len())),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("next-model-{pid:?}")))
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal_copy.bg_surface_hover))
                            .text_size(px(11.0))
                            .text_color(palette.text_secondary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cycle_model(pid, &ids_next, 1, cx);
                            }))
                            .child("›"),
                    ),
            );
        }

        if codex && !model_rows.is_empty() {
            let popover = cx.entity().downgrade();
            model_row = model_row.child(render_tier_select(
                "popover-codex-tier",
                shown_tier,
                &tiers,
                self.tier_menu_open,
                palette,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.tier_menu_open = !this.tier_menu_open;
                    cx.notify();
                }),
                move |tier, cx| {
                    let _ = popover.update(cx, |this, cx| {
                        this.provider_ui.entry(pid).or_default().selected_tier = Some(tier);
                        this.close_tier_menu(cx);
                    });
                },
            ));
        }

        // Decision rows recessed surface (flattened without extra outer border clutter)
        let decisions = div()
            .w_full()
            .rounded(px(8.0))
            .bg(palette.bg_surface)
            .px(px(10.0))
            .py(px(2.0))
            .flex()
            .flex_col()
            .child(render_decision_row(
                "容量",
                false,
                true,
                palette,
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_info)
                            .child(capacity_headline),
                    )
                    .child(
                        div()
                            .font_family(mono_font_family())
                            .text_size(px(10.5))
                            .text_color(palette.text_secondary)
                            .child(capacity_sub),
                    ),
            ))
            .child(render_decision_row(
                "防降额",
                true,
                false,
                palette,
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_x(px(6.0))
                    .gap_y(px(2.0))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_secondary)
                                    .child(if radar.inferred_full_week_usd.is_none() {
                                        "已用"
                                    } else {
                                        "满周估算"
                                    }),
                            )
                            .child(render_money_inline(
                                Some(radar.inferred_full_week_usd.unwrap_or(radar.used_cycle_usd)),
                                Some(if radar.inferred_full_week_usd.is_none() {
                                    radar.used_cycle_cny
                                } else {
                                    radar.inferred_full_week_cny.unwrap_or(radar.used_cycle_cny)
                                }),
                                currency,
                                px(12.0),
                                px(11.0),
                                FontWeight::SEMIBOLD,
                                palette.text_primary,
                                palette.text_secondary,
                            )),
                    )
                    .child(
                        div()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(nerf_border)
                            .bg(nerf_bg)
                            .px(px(5.0))
                            .py(px(1.0))
                            .font_family(mono_font_family())
                            .text_size(px(10.5))
                            .text_color(nerf_fg)
                            .child(nerf_delta_label),
                    ),
            ))
            .child(render_decision_row(
                "防限速",
                true,
                false,
                palette,
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_x(px(6.0))
                    .gap_y(px(2.0))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .gap(px(2.0))
                            .font_family(mono_font_family())
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(format_tps(last_tps)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_secondary)
                                    .child(format!("/ 均 {} t/s", format_tps(mean_tps))),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child(format!("({sample_count}/{request_count})")),
                            ),
                    )
                    .child(render_sparkline(
                        spark_samples,
                        spark_baseline,
                        speed_status,
                        palette,
                        54.0,
                        16.0,
                    ))
                    .child(
                        div()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(speed_border)
                            .bg(speed_bg)
                            .px(px(5.0))
                            .py(px(1.0))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(speed_fg)
                            .child(speed_label),
                    ),
            ));

        let is_empty_provider =
            provider.freshness == FreshnessState::Empty && unique_ids.is_empty();

        let mut card = div()
            .w_full()
            .flex_shrink_0()
            .rounded(px(11.0))
            .border_1()
            .border_color(palette.border_subtle)
            .bg(palette.bg_card)
            .hover(move |s| {
                s.bg(pal_copy.bg_card_hover)
                    .border_color(pal_copy.border_strong)
            })
            .px(px(10.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(title_bar)
            .child(quota_grid);

        if is_empty_provider {
            card = card.child(
                div()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(palette.bg_surface)
                    .px(px(10.0))
                    .py(px(7.0))
                    .text_size(px(11.0))
                    .text_color(palette.text_muted)
                    .child(if codex {
                        "暂未读取到 Codex 本地日志，可在主面板「设置」中检查目录。"
                    } else {
                        "暂未读取到 Antigravity 实时额度，请在设置中启用 statusLine 桥接。"
                    }),
            );
        } else {
            card = card.child(model_row).child(decisions);
        }

        if expanded {
            card = card.child(render_details(provider, active, models, palette));
        }

        card
    }
}

fn render_decision_row(
    label: &'static str,
    border_top: bool,
    align_top: bool,
    palette: &ThemePalette,
    content: impl IntoElement,
) -> impl IntoElement {
    let mut row = div()
        .flex()
        .flex_row()
        .when(align_top, |r| r.items_start())
        .when(!align_top, |r| r.items_center())
        .justify_between()
        .gap(px(8.0))
        .py(px(4.5))
        .child(
            div()
                .w(px(42.0))
                .flex_shrink_0()
                .when(align_top, |d| d.pt(px(1.5)))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(label),
        )
        .child(content);
    if border_top {
        row = row.border_t_1().border_color(palette.border_inner);
    }
    row
}

fn render_detail_group_title(title: &'static str, palette: &ThemePalette) -> gpui::Div {
    div()
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_muted)
        .child(title)
}

fn render_details(
    provider: &ProviderView,
    active: Option<&ModelBreakdownView>,
    models: &[ModelBreakdownView],
    palette: &ThemePalette,
) -> impl IntoElement {
    let mut section = div()
        .border_t_1()
        .border_color(palette.border_subtle)
        .pt(px(8.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .text_size(px(11.0))
        .child(render_detail_group_title("Token 计费拆解", palette));

    if let Some(stats) = active.map(|a| &a.stats) {
        let rows = [
            (
                "总输入",
                stats.total_input_tokens,
                stats.token_costs.input_usd,
            ),
            (
                "缓存命中",
                stats.cache_read_tokens,
                stats.token_costs.cached_input_usd,
            ),
            (
                "未缓存输入",
                stats.uncached_input_tokens,
                stats.token_costs.uncached_input_usd,
            ),
            (
                "缓存写入",
                stats.cache_write_tokens,
                stats.token_costs.cache_write_input_usd,
            ),
            ("输出", stats.output_tokens, stats.token_costs.output_usd),
        ];
        for pair in rows.chunks(2) {
            let mut line = div().flex().flex_row().gap(px(10.0));
            for &(label, tokens, cost) in pair {
                line = line.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .gap(px(4.0))
                        .child(div().text_color(palette.text_secondary).child(label))
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_color(palette.text_primary)
                                .child(format!(
                                    "{} ({})",
                                    format_tokens(tokens, true),
                                    format_usd(Some(cost))
                                )),
                        ),
                );
            }
            if pair.len() == 1 {
                let (last_label, last_val) = if provider.provider == ProviderId::Codex {
                    (
                        "其中推理",
                        format!(
                            "{} ({})",
                            format_tokens(stats.reasoning_tokens, true),
                            format_usd(Some(stats.token_costs.reasoning_output_usd))
                        ),
                    )
                } else {
                    ("缓存节省", format_usd(Some(stats.cache_savings_usd)))
                };
                line = line.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .gap(px(4.0))
                        .child(div().text_color(palette.text_secondary).child(last_label))
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_color(palette.text_primary)
                                .child(last_val),
                        ),
                );
            }
            section = section.child(line);
        }
    } else {
        section = section.child(
            div()
                .text_color(palette.text_secondary)
                .child("当前选择暂无模型请求记录"),
        );
    }

    let coverage = active
        .map(|a| a.stats.coverage_percent)
        .unwrap_or(provider.windows.this_week.coverage_percent);
    section = section.child(
        div()
            .font_family(mono_font_family())
            .text_color(palette.text_secondary)
            .child(format!(
                "{}价格覆盖率 {coverage:.1}%",
                if active.is_some() {
                    "所选模型"
                } else {
                    "平台本周"
                }
            )),
    );

    let others: Vec<&ModelBreakdownView> = models
        .iter()
        .filter(|m| {
            active.is_none_or(|a| m.model_id != a.model_id || m.service_tier != a.service_tier)
        })
        .collect();
    if !others.is_empty() {
        let mut list = div()
            .border_t_1()
            .border_color(palette.border_inner)
            .pt(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.5))
            .child(render_detail_group_title("本周其他模型", palette));
        for m in others {
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(palette.text_primary)
                            .child(format!(
                                "{} · {}",
                                m.display_name,
                                tier_label(m.service_tier)
                            )),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font_family())
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "{} · {}",
                                format_tokens(m.stats.total_tokens, true),
                                format_usd(Some(m.stats.total_cost_usd))
                            )),
                    ),
            );
        }
        section = section.child(list);
    }

    if !provider.secondary_buckets.is_empty() {
        let mut list = div()
            .border_t_1()
            .border_color(palette.border_inner)
            .pt(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(render_detail_group_title("分模型实时额度", palette));
        for b in &provider.secondary_buckets {
            let win = match b.window_kind {
                quota_core::model::WindowKind::Weekly => "周",
                quota_core::model::WindowKind::FiveHour => "5h",
                quota_core::model::WindowKind::Other => "额度",
            };
            let rem = b.remaining_percent;
            let bar_frac = rem.map_or(0.0, |v| (v / 100.0).clamp(0.0, 1.0) as f32);
            let bar_color = match rem {
                Some(v) if v <= 15.0 => palette.tone_danger,
                Some(v) if v <= 40.0 => palette.tone_warn,
                Some(_) => palette.tone_good,
                None => palette.tone_empty,
            };
            let pct_text = if b.disabled {
                "未启用".to_string()
            } else {
                rem.map(|v| format!("{v:.0}%"))
                    .unwrap_or_else(|| "—".to_string())
            };
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(palette.text_primary)
                            .child(format!("{} · {win}", b.label)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_shrink_0()
                            .gap(px(6.0))
                            .when(!b.disabled && rem.is_some(), |row| {
                                row.child(
                                    div()
                                        .w(px(36.0))
                                        .h(px(4.5))
                                        .rounded_full()
                                        .bg(palette.bg_track)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(bar_frac))
                                                .rounded_full()
                                                .bg(bar_color),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .w(px(32.0))
                                    .text_right()
                                    .font_family(mono_font_family())
                                    .text_color(palette.text_primary)
                                    .child(pct_text),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(palette.freshness_color(b.freshness))
                                    .child(freshness_label(b.freshness)),
                            ),
                    ),
            );
        }
        section = section.child(list);
    }

    for warn in &provider.diagnostics.warnings {
        section = section.child(
            div()
                .rounded(px(6.0))
                .bg(palette.warn_soft_bg)
                .px(px(6.0))
                .py(px(3.0))
                .text_color(palette.text_warn)
                .child(warn.clone()),
        );
    }

    section
}

fn measure_section_height(
    heights: Rc<PopoverSectionHeights>,
    slot: u8,
    tx: Option<UnboundedSender<HostCommand>>,
) -> AnyElement {
    canvas(
        move |bounds, _window, _cx| {
            let h: f32 = bounds.size.height.into();
            match slot {
                0 => heights.header.set(h),
                1 => heights.content.set(h),
                _ => {
                    heights.footer.set(h);
                    let hh = heights.header.get();
                    let ch = heights.content.get();
                    if hh > 0.0 && ch > 0.0 && h > 0.0 {
                        // 2px outer panel border + 1px header bottom border + 1px footer top border.
                        let target = (4.0 + hh + ch + h)
                            .ceil()
                            .clamp(POPOVER_MIN_HEIGHT, POPOVER_MAX_HEIGHT);
                        if (target - heights.last_reported.get()).abs() > 1.0 {
                            heights.last_reported.set(target);
                            if let Some(tx) = &tx {
                                let _ = tx.send(HostCommand::ResizePopover(target));
                            }
                        }
                    }
                }
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}
