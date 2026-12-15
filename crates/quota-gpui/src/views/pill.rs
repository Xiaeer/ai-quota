use chrono::Utc;
use gpui::{
    div, img, prelude::*, px, relative, rgba, Context, Entity, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Window,
};
use quota_core::model::{FreshnessState, PillHealthTone, ProviderId};

use crate::assets::{embedded_image, ANTIGRAVITY_LOGO_PATH, CODEX_LOGO_PATH};
use crate::format::{format_duration_short, format_tokens, is_old_tps, seconds_until};
use crate::state::{HostCommand, QuotaStore};
use crate::theme::{mono_font_family, ui_font_family, ResolvedTheme, ThemePalette};

pub struct PillView {
    store: Entity<QuotaStore>,
    drag_origin: Option<Point<Pixels>>,
    drag_started: bool,
    last_window_hovered: bool,
    rendered_at_ms: i64,
}

impl PillView {
    pub fn new(store: Entity<QuotaStore>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            drag_origin: None,
            drag_started: false,
            last_window_hovered: false,
            rendered_at_ms: 0,
        }
    }

    // Keep the native hover fallback for drag/menu tracking, but avoid
    // scheduling a GPUI frame when every visible time-dependent value matches.
    pub fn refresh_clock(&self, window: &Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let now = Utc::now().timestamp_millis();
        let old = self.rendered_at_ms;
        let tps = store.config.desktop.pill_mode == "quota-tps";
        let changed = store.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.pill.providers.iter().any(|badge| {
                let before = seconds_until(badge.reset_at_ms, old);
                let after = seconds_until(badge.reset_at_ms, now);
                if (before == Some(0)) != (after == Some(0)) {
                    return true;
                }
                if store.pill_docked {
                    return false;
                }
                if tps && badge.last_tps.is_some() {
                    return is_old_tps(badge.last_tps_at_ms, old)
                        != is_old_tps(badge.last_tps_at_ms, now);
                }
                let countdown = tps
                    || (badge.freshness == FreshnessState::Live
                        && badge.tone == PillHealthTone::Danger);
                countdown && before.map(clock_bucket) != after.map(clock_bucket)
            })
        });
        if changed || self.last_window_hovered != crate::platform::window_hovered(window) {
            cx.notify();
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        match event.button {
            MouseButton::Left => {
                self.drag_origin = Some(event.position);
                self.drag_started = false;
            }
            MouseButton::Right => {
                self.drag_origin = None;
                self.drag_started = false;
            }
            _ => {}
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag_origin = None;
            self.drag_started = false;
            return;
        }
        if self.drag_started {
            return;
        }
        let Some(origin) = self.drag_origin else {
            return;
        };
        let dx = (event.position.x - origin.x).abs();
        let dy = (event.position.y - origin.y).abs();
        if dx > px(4.0) || dy > px(4.0) {
            self.drag_origin = None;
            self.drag_started = true;
            self.store.read(cx).send(HostCommand::StartPillDrag);
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event.button {
            MouseButton::Left => {
                let was_click = self.drag_origin.take().is_some() && !self.drag_started;
                self.drag_started = false;
                if was_click {
                    let store = self.store.read(cx);
                    // In hover auto-open mode, left-click on the pill is disabled (hover opens,
                    // drag moves, right-click opens menu).
                    if !store.config.desktop.pill_hover_popover {
                        store.send(HostCommand::TogglePopover {
                            anchor: None,
                            toggle: true,
                            activate: true,
                        });
                    }
                }
            }
            MouseButton::Right => {
                // Trigger native context menu on button UP after GPUI releases mouse capture.
                self.drag_origin = None;
                self.drag_started = false;
                self.store.read(cx).send(HostCommand::ShowPillMenu);
            }
            _ => {}
        }
    }
}

// Match format_duration_short, including changes between units.
fn clock_bucket(seconds: i64) -> (i64, i64) {
    let unit = match seconds {
        86_400.. => 3600,
        60.. => 60,
        _ => 1,
    };
    (unit, seconds / unit)
}

impl Render for PillView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Window-level hover also handles mouse leave during native drag and menu tracking.
        let win_hovered = crate::platform::window_hovered(window);
        if win_hovered != self.last_window_hovered {
            self.last_window_hovered = win_hovered;
            self.store
                .read(cx)
                .send(HostCommand::SetPillHovered(win_hovered));
        }

        let store = self.store.read(cx);
        let theme_kind = ResolvedTheme::resolve(&store.config.desktop.theme, window.appearance());
        let palette = ThemePalette::for_theme(theme_kind);
        let hovered = store.pill_hovered;
        let docked = store.pill_docked;
        let mode_tps = store.config.desktop.pill_mode == "quota-tps";
        let idle_opacity = store.config.desktop.pill_idle_opacity.clamp(0.15, 1.0) as f32;
        let opacity = if hovered { 1.0 } else { idle_opacity };
        let now_ms = Utc::now().timestamp_millis();
        self.rendered_at_ms = now_ms;

        let providers = store
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.pill.providers.as_slice())
            .unwrap_or_default();
        let has_pill_data = store.snapshot.is_some();
        let last_error = store.last_error.as_ref();

        let outer = div()
            .id("ai-quota-pill-root")
            .when(cfg!(target_os = "macos"), |root| {
                root.child(crate::platform::hover_events(win_hovered))
            })
            .size_full()
            .bg(rgba(0x00000000))
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .opacity(opacity)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up));

        if docked {
            let mut strip = div()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(px(3.0));
            if providers.is_empty() {
                strip = strip.child(div().flex_1().bg(palette.tone_empty));
            } else {
                for badge in providers {
                    let expired = badge.freshness == FreshnessState::Expired
                        || seconds_until(badge.reset_at_ms, now_ms) == Some(0);
                    let tone = if expired {
                        PillHealthTone::Empty
                    } else {
                        badge.tone
                    };
                    strip = strip.child(div().flex_1().bg(palette.pill_dot_color(tone)));
                }
            }
            return outer.child(strip);
        }

        let pill_border = if hovered {
            palette.border_strong
        } else if palette.is_light {
            rgba(0x0f172a2c).into()
        } else {
            palette.border_subtle
        };
        let mut body = div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .px(px(8.0))
            .rounded_full()
            .bg(palette.bg_pill)
            .border_1()
            .border_color(pill_border)
            .overflow_hidden();

        if providers.is_empty() {
            let label = if last_error.is_some() {
                "读取失败"
            } else if has_pill_data {
                "未启用平台"
            } else {
                "AI Quota"
            };
            body = body.child(
                div()
                    .text_size(px(12.0))
                    .text_color(if last_error.is_some() {
                        palette.text_warn
                    } else {
                        palette.text_secondary
                    })
                    .child(label),
            );
            return outer.child(body);
        }

        for (idx, badge) in providers.iter().enumerate() {
            if idx > 0 {
                body = body.child(
                    div()
                        .w(px(1.0))
                        .h(px(14.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(if palette.is_light {
                            palette.border_subtle
                        } else {
                            palette.text_muted
                        }),
                );
            }
            let reset_secs = seconds_until(badge.reset_at_ms, now_ms);
            let expired = badge.freshness == FreshnessState::Expired || reset_secs == Some(0);
            let pct = if expired {
                None
            } else {
                badge.remaining_percent
            };
            let tone = if expired {
                PillHealthTone::Empty
            } else {
                badge.tone
            };
            let stale = badge.freshness == FreshnessState::Stale || expired;
            let estimate = badge.freshness == FreshnessState::OfflineEstimated;
            let old_tps = badge.last_tps.is_some() && is_old_tps(badge.last_tps_at_ms, now_ms);
            let reset_text = reset_secs.map(|s| format_duration_short(Some(s)));
            let detail = if mode_tps {
                if old_tps {
                    Some("旧TPS".to_string())
                } else if let Some(tps) = badge.last_tps {
                    Some(format!(
                        "{}t/s",
                        format_tokens(tps.round().max(0.0) as u64, true)
                    ))
                } else {
                    reset_text
                }
            } else if badge.freshness == FreshnessState::Live && tone == PillHealthTone::Danger {
                reset_text
            } else {
                None
            };

            let logo_path = match badge.provider {
                ProviderId::Antigravity => ANTIGRAVITY_LOGO_PATH,
                ProviderId::Codex => CODEX_LOGO_PATH,
            };

            let mut item = div()
                .flex()
                .min_w_0()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(3.5))
                .child(
                    img(embedded_image(logo_path))
                        .size(px(16.5))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                );

            if pct.is_some() {
                item = item.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.5))
                        .text_color(palette.text_secondary)
                        .child(badge.window_label.clone()),
                );
            }

            item = item.child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font_family())
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.pill_text_color(tone))
                    .child(match pct {
                        Some(v) => format!("{}%", v.round() as i64),
                        None => "—".to_string(),
                    }),
            );

            if stale || estimate {
                item = item.child(
                    div()
                        .flex_shrink_0()
                        .rounded(px(3.5))
                        .bg(palette.bg_surface)
                        .px(px(2.5))
                        .text_size(px(9.5))
                        .text_color(palette.text_muted)
                        .child(if stale { "旧" } else { "估" }),
                );
            }

            if let Some(detail_text) = detail {
                item = item.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .pl(px(1.5))
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .text_color(if old_tps {
                            palette.text_muted
                        } else {
                            palette.text_secondary
                        })
                        .child(detail_text),
                );
            } else if !mode_tps && let Some(v) = pct {
                let frac = (v / 100.0).clamp(0.0, 1.0) as f32;
                item = item.child(
                    div()
                        .h(px(5.5))
                        .w(px(22.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(palette.bg_track)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(frac))
                                .rounded_full()
                                .bg(palette.pill_dot_color(tone)),
                        ),
                );
            }

            body = body.child(item);
        }

        outer.child(body)
    }
}
