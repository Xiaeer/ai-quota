use chrono::Utc;
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, SharedString};
use quota_core::config::WindowCacheConfig;
use quota_core::model::{AgyStatuslineState, CurrencyMode, DashboardViewModel, ProviderId};
use quota_core::pricing::PriceOverrideEdit;

use crate::format::{format_rate_per_m, format_relative_age};
use crate::state::HostCommand;
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::components::select::{render_select, SelectLayout, SelectOption};
use crate::views::components::toggle::render_toggle_switch;
use crate::views::panel::MainPanelView;

pub fn render_settings_tab(
    view: &MainPanelView,
    vm: &DashboardViewModel,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(render_general_card(view, palette, cx))
        .child(render_integrations_card(view, vm, palette, cx))
        .child(render_pricing_card(view, palette, cx))
        .into_any_element()
}

pub fn render_save_bar(
    view: &MainPanelView,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> Option<gpui::Div> {
    let pal = *palette;
    let dirty = view.is_draft_dirty(cx);
    let saving = view.store.read(cx).config_writes > 0;
    if !dirty && !saving && view.settings_validation_error.is_none() {
        return None;
    }
    let mut card = div()
        .flex_shrink_0()
        .w_full()
        .border_b_1()
        .border_color(if dirty && !saving {
            palette.warn_soft_border
        } else {
            palette.border_subtle
        })
        .bg(palette.bg_elevated)
        .px(px(20.0))
        .py(px(9.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(div().flex().flex_row().items_center().gap(px(8.0)).when(
                    dirty && !saving,
                    |el| {
                        el.child(
                            div()
                                .rounded(px(5.0))
                                .bg(palette.warn_soft_bg)
                                .border_1()
                                .border_color(palette.warn_soft_border)
                                .px(px(7.0))
                                .py(px(2.0))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_warn)
                                .child("有未保存更改"),
                        )
                    },
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .when(dirty && !saving, |el| {
                            el.child(
                                div()
                                    .id("settings-discard")
                                    .h(px(30.0))
                                    .px(px(11.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .bg(palette.bg_surface)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(pal.bg_surface_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let (cfg, rev) = {
                                            let s = this.store.read(cx);
                                            (s.config.clone(), s.config_revision)
                                        };
                                        this.reset_draft_from(&cfg, rev, cx);
                                        cx.notify();
                                    }))
                                    .child("放弃草稿"),
                            )
                        })
                        .child(
                            div()
                                .id("settings-save")
                                .h(px(30.0))
                                .px(px(14.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette.brand_agy_border)
                                .bg(palette.brand_agy_soft)
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.brand_agy_text)
                                .when(!saving && dirty, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(pal.brand_agy_soft_hover))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_settings_save(cx);
                                        }))
                                })
                                .when(saving || !dirty, |el| el.opacity(0.5))
                                .child(if saving {
                                    "保存中…"
                                } else {
                                    "保存设置并应用"
                                }),
                        ),
                ),
        );

    if let Some(err) = &view.settings_validation_error {
        card = card.child(
            div()
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.danger_soft_border)
                .bg(palette.danger_soft_bg)
                .px(px(10.0))
                .py(px(6.0))
                .text_size(px(12.0))
                .text_color(palette.text_danger)
                .child(err.clone()),
        );
    }

    Some(card)
}

fn render_general_card(
    view: &MainPanelView,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let draft = &view.draft;
    let inputs = view.settings_inputs();

    let currency_opts = [
        SelectOption::new("both", "双币（USD + CNY）"),
        SelectOption::new("usd", "仅 USD ($)"),
        SelectOption::new("cny", "仅 CNY (¥)"),
    ];
    let theme_opts = [
        SelectOption::new("dark", "深色"),
        SelectOption::new("light", "浅色"),
        SelectOption::new("system", "跟随系统"),
    ];
    let pill_mode_opts = [
        SelectOption::new("quota", "精简额度"),
        SelectOption::new("quota-tps", "额度 + TPS / 倒计时"),
    ];
    let agy_plan_opts = [
        SelectOption::new("pro", "Google AI Pro ($19.99/月)"),
        SelectOption::new("ultra", "Google AI Ultra ($249.99/月)"),
        SelectOption::new("plus", "Google AI Plus ($9.99/月)"),
        SelectOption::new("free", "Free ($0/月)"),
        SelectOption::new("custom", "自定义月费"),
    ];
    let cdx_plan_opts = [
        SelectOption::new("plus", "ChatGPT Plus ($20/月)"),
        SelectOption::new("pro", "ChatGPT Pro ($200/月)"),
        SelectOption::new("team", "ChatGPT Team ($25/月)"),
        SelectOption::new("free", "Free ($0/月)"),
        SelectOption::new("custom", "自定义月费"),
    ];

    let cur_str = match draft.currency {
        CurrencyMode::Both => "both",
        CurrencyMode::Usd => "usd",
        CurrencyMode::Cny => "cny",
    };

    let e_cur = cx.entity().downgrade();
    let e_theme = cx.entity().downgrade();
    let e_pmode = cx.entity().downgrade();
    let e_agy = cx.entity().downgrade();
    let e_cdx = cx.entity().downgrade();

    let mut card = div()
        .w_full()
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_card)
        .shadow(palette.card_shadow())
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child("汇率、订阅套餐与悬浮胶囊"),
        );

    // Form rows (2-column grid)
    card = card
        .child(two_col(
            field_box(
                "USD → CNY 汇率",
                inputs.usd_to_cny.clone().into_any_element(),
                palette,
            ),
            field_box(
                "全局呼出热键（留空禁用）",
                inputs.global_hotkey.clone().into_any_element(),
                palette,
            ),
        ))
        .child(two_col(
            field_box(
                "默认币种",
                render_select(
                    "set-currency",
                    cur_str,
                    &currency_opts,
                    view.is_select_open("set-currency"),
                    false,
                    SelectLayout::Fill(180.0),
                    palette,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_select("set-currency", cx);
                    }),
                    move |val, _, cx| {
                        let _ = e_cur.update(cx, |this, cx| {
                            this.draft.currency = match val.as_str() {
                                "usd" => CurrencyMode::Usd,
                                "cny" => CurrencyMode::Cny,
                                _ => CurrencyMode::Both,
                            };
                            this.open_select = None;
                            cx.notify();
                        });
                    },
                ),
                palette,
            ),
            field_box(
                "界面主题",
                render_select(
                    "set-theme",
                    &draft.desktop.theme,
                    &theme_opts,
                    view.is_select_open("set-theme"),
                    false,
                    SelectLayout::Fill(180.0),
                    palette,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_select("set-theme", cx);
                    }),
                    move |val, _, cx| {
                        let _ = e_theme.update(cx, |this, cx| {
                            this.draft.desktop.theme = val;
                            this.open_select = None;
                            cx.notify();
                        });
                    },
                ),
                palette,
            ),
        ))
        .child(two_col(
            field_box(
                "悬浮胶囊模式",
                render_select(
                    "set-pill-mode",
                    &draft.desktop.pill_mode,
                    &pill_mode_opts,
                    view.is_select_open("set-pill-mode"),
                    false,
                    SelectLayout::Fill(180.0),
                    palette,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_select("set-pill-mode", cx);
                    }),
                    move |val, _, cx| {
                        let _ = e_pmode.update(cx, |this, cx| {
                            this.draft.desktop.pill_mode = val;
                            this.open_select = None;
                            cx.notify();
                        });
                    },
                ),
                palette,
            ),
            field_box(
                "胶囊空闲不透明度 (0.15–1.0)",
                inputs.pill_idle_opacity.clone().into_any_element(),
                palette,
            ),
        ))
        .child(two_col(
            field_box(
                "Antigravity 订阅套餐",
                render_select(
                    "set-agy-plan",
                    &draft.antigravity.plan,
                    &agy_plan_opts,
                    view.is_select_open("set-agy-plan"),
                    false,
                    SelectLayout::Fill(180.0),
                    palette,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_select("set-agy-plan", cx);
                    }),
                    move |val, _, cx| {
                        let _ = e_agy.update(cx, |this, cx| {
                            this.draft.antigravity.plan = val;
                            this.open_select = None;
                            cx.notify();
                        });
                    },
                ),
                palette,
            ),
            field_box(
                "Codex 订阅套餐",
                render_select(
                    "set-cdx-plan",
                    &draft.codex.plan,
                    &cdx_plan_opts,
                    view.is_select_open("set-cdx-plan"),
                    false,
                    SelectLayout::Fill(180.0),
                    palette,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_select("set-cdx-plan", cx);
                    }),
                    move |val, _, cx| {
                        let _ = e_cdx.update(cx, |this, cx| {
                            this.draft.codex.plan = val;
                            this.open_select = None;
                            cx.notify();
                        });
                    },
                ),
                palette,
            ),
        ));

    if draft.antigravity.plan == "custom" || draft.codex.plan == "custom" {
        card = card.child(two_col(
            if draft.antigravity.plan == "custom" {
                field_box(
                    "Antigravity 自定义月费 ($)",
                    inputs.agy_custom_monthly.clone().into_any_element(),
                    palette,
                )
            } else {
                div().flex_1()
            },
            if draft.codex.plan == "custom" {
                field_box(
                    "Codex 自定义月费 ($)",
                    inputs.codex_custom_monthly.clone().into_any_element(),
                    palette,
                )
            } else {
                div().flex_1()
            },
        ));
    }

    // Toggle switches (2-col)
    let switches = div()
        .w_full()
        .border_t_1()
        .border_color(palette.border_inner)
        .pt(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(two_col(
            toggle_row(
                "sw-agy-en",
                "启用 Antigravity 本地监控",
                draft.antigravity.enabled,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.antigravity.enabled = !this.draft.antigravity.enabled;
                    cx.notify();
                }),
            ),
            toggle_row(
                "sw-cdx-en",
                "启用 Codex 本地监控",
                draft.codex.enabled,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.codex.enabled = !this.draft.codex.enabled;
                    cx.notify();
                }),
            ),
        ))
        .child(two_col(
            toggle_row(
                "sw-pill-show",
                "显示桌面悬浮迷你胶囊",
                draft.desktop.show_pill,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.desktop.show_pill = !this.draft.desktop.show_pill;
                    cx.notify();
                }),
            ),
            toggle_row(
                "sw-pill-dock",
                "胶囊贴边时自动收起",
                draft.desktop.pill_auto_dock,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.desktop.pill_auto_dock = !this.draft.desktop.pill_auto_dock;
                    cx.notify();
                }),
            ),
        ))
        .child(two_col(
            toggle_row(
                "sw-pill-hover",
                "鼠标悬停胶囊时自动弹出快查弹窗",
                draft.desktop.pill_hover_popover,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.desktop.pill_hover_popover = !this.draft.desktop.pill_hover_popover;
                    cx.notify();
                }),
            ),
            toggle_row(
                "sw-pill-fs",
                "全屏游戏 / 视频 / 演示时自动隐藏胶囊",
                draft.desktop.pill_hide_fullscreen,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.desktop.pill_hide_fullscreen =
                        !this.draft.desktop.pill_hide_fullscreen;
                    cx.notify();
                }),
            ),
        ))
        .child(two_col(
            toggle_row(
                "sw-autostart",
                crate::platform::AUTOSTART_LABEL,
                draft.desktop.autostart,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.desktop.autostart = !this.draft.desktop.autostart;
                    cx.notify();
                }),
            ),
            div().when(crate::performance::SUPPORTED, |el| {
                el.child(toggle_row(
                    "sw-performance-log",
                    "本地性能记录",
                    draft.desktop.performance_logging,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.draft.desktop.performance_logging =
                            !this.draft.desktop.performance_logging;
                        cx.notify();
                    }),
                ))
                .child(
                    div()
                        .mt(px(5.0))
                        .text_size(px(11.5))
                        .text_color(palette.text_secondary)
                        .child("每 5 分钟记录 AI Quota 的读写量、CPU 和内存，保留 30 天。"),
                )
            }),
        ));

    // Directory overrides
    let dirs_section = div()
        .w_full()
        .border_t_1()
        .border_color(palette.border_inner)
        .pt(px(12.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child("本地日志目录覆盖（留空则自动探测默认路径）"),
        )
        .child(field_box(
            "Codex 日志根目录",
            inputs.codex_home.clone().into_any_element(),
            palette,
        ))
        .child(two_col(
            field_box(
                "AGY CLI 日志目录",
                inputs.agy_cli_dir.clone().into_any_element(),
                palette,
            ),
            field_box(
                "AGY App 日志目录",
                inputs.agy_app_dir.clone().into_any_element(),
                palette,
            ),
        ));

    card.child(switches)
        .child(render_window_cache_section(view, palette, cx))
        .child(dirs_section)
}

fn render_window_cache_section(
    view: &MainPanelView,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let cache = view.draft.desktop.window_cache;
    let defaults = WindowCacheConfig::default();
    let delay_select = |id: &'static str,
                        selected: i32,
                        default: i32,
                        choices: &[i32],
                        set: fn(&mut WindowCacheConfig, i32)| {
        let options: Vec<_> = choices
            .iter()
            .map(|&seconds| {
                let mut label = match seconds {
                    -1 => "永不释放".to_owned(),
                    0 => "立即释放".to_owned(),
                    1..60 => format!("{seconds} 秒"),
                    _ => format!("{} 分钟", seconds / 60),
                };
                if seconds == default {
                    label.push_str("（默认）");
                }
                SelectOption::new(seconds.to_string(), label)
            })
            .collect();
        let panel = cx.entity().downgrade();
        render_select(
            id,
            &selected.to_string(),
            &options,
            view.is_select_open(id),
            false,
            SelectLayout::Fill(140.0),
            palette,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_select(id, cx);
            }),
            move |value, _, cx| {
                if let Ok(seconds) = value.parse() {
                    let _ = panel.update(cx, |this, cx| {
                        set(&mut this.draft.desktop.window_cache, seconds);
                        this.close_select(cx);
                    });
                }
            },
        )
    };

    div()
        .w_full()
        .border_t_1()
        .border_color(palette.border_inner)
        .pt(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child("窗口内存管理"),
        )
        .child(two_col(
            field_box(
                "主面板延迟释放",
                delay_select(
                    "set-panel-cache",
                    cache.panel_seconds,
                    defaults.panel_seconds,
                    &WindowCacheConfig::PANEL_OPTIONS,
                    |cache, seconds| cache.panel_seconds = seconds,
                ),
                palette,
            ),
            field_box(
                "快查延迟释放",
                delay_select(
                    "set-popover-cache",
                    cache.popover_seconds,
                    defaults.popover_seconds,
                    &WindowCacheConfig::POPOVER_OPTIONS,
                    |cache, seconds| cache.popover_seconds = seconds,
                ),
                palette,
            ),
        ))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_secondary)
                .child(
                    "窗口隐藏后开始计时。延迟释放可加快重开，释放后仍保留页面状态和未保存的设置。",
                ),
        )
}

fn render_integrations_card(
    view: &MainPanelView,
    vm: &DashboardViewModel,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let draft = &view.draft;
    let inputs = view.settings_inputs();
    let (statusline_busy, web_status) = {
        let s = view.store.read(cx);
        (s.statusline_busy, s.web_status.clone())
    };
    let agy_diag = vm
        .providers
        .iter()
        .find(|p| p.provider == ProviderId::Antigravity)
        .map(|p| &p.diagnostics);
    let now_ms = Utc::now().timestamp_millis();

    let (sl_label, sl_bg, sl_fg) = match agy_diag.and_then(|d| d.statusline_state) {
        Some(AgyStatuslineState::Configured) => {
            ("已配置桥接", palette.good_soft_bg, palette.text_good)
        }
        Some(AgyStatuslineState::Missing) => ("未配置", palette.bg_surface, palette.text_secondary),
        Some(AgyStatuslineState::Disabled) => ("已禁用", palette.warn_soft_bg, palette.text_warn),
        Some(AgyStatuslineState::OtherHook) => {
            ("检测到其他 Hook", palette.warn_soft_bg, palette.text_warn)
        }
        Some(AgyStatuslineState::Unreadable) => {
            ("配置不可读", palette.danger_soft_bg, palette.text_danger)
        }
        None => ("未知状态", palette.bg_surface, palette.text_muted),
    };
    let sl_age = format_relative_age(agy_diag.and_then(|d| d.statusline_snapshot_at_ms), now_ms);

    let alerts_block = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(crate::platform::NOTIFICATION_LABEL),
        )
        .child(two_col(
            toggle_row(
                "sw-alert-en",
                "启用低额度与耗尽通知提醒",
                draft.alerts.enabled,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.alerts.enabled = !this.draft.alerts.enabled;
                    cx.notify();
                }),
            ),
            field_box(
                "低额度提醒阈值 (%)",
                inputs.low_quota_threshold.clone().into_any_element(),
                palette,
            ),
        ))
        .child(two_col(
            toggle_row(
                "sw-alert-early",
                "提前耗尽提醒（预计早于重置耗尽）",
                draft.alerts.notify_early_exhaustion,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.alerts.notify_early_exhaustion =
                        !this.draft.alerts.notify_early_exhaustion;
                    cx.notify();
                }),
            ),
            toggle_row(
                "sw-alert-throttle",
                "疑似持续限速提醒（30 分钟冷却）",
                draft.alerts.notify_throttle,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.alerts.notify_throttle = !this.draft.alerts.notify_throttle;
                    cx.notify();
                }),
            ),
        ));

    let statusline_block = div()
        .w_full()
        .border_t_1()
        .border_color(palette.border_inner)
        .pt(px(12.0))
        .flex()
        .flex_row()
        .items_center()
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
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("Antigravity statusLine 实时额度桥接"),
                        )
                        .child(
                            div()
                                .rounded(px(5.0))
                                .bg(sl_bg)
                                .px(px(6.0))
                                .py(px(1.0))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sl_fg)
                                .child(sl_label),
                        ),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .text_color(palette.text_secondary)
                        .child(format!(
                            "写入 ~/.gemini/settings.json 零入侵采集官方剩余额度 · 最近快照：{sl_age}"
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("btn-sl-install")
                        .h(px(30.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.brand_agy_border)
                        .bg(palette.brand_agy_soft)
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.brand_agy_text)
                        .when(!statusline_busy, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(pal.brand_agy_soft_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store.read(cx).send(HostCommand::SetupAgyStatusline {
                                        uninstall: false,
                                    });
                                }))
                        })
                        .when(statusline_busy, |el| el.opacity(0.5))
                        .child("一键配置 statusLine"),
                )
                .child(
                    div()
                        .id("btn-sl-uninstall")
                        .h(px(30.0))
                        .px(px(11.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .text_color(palette.text_secondary)
                        .when(!statusline_busy, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(pal.bg_surface_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store.read(cx).send(HostCommand::SetupAgyStatusline {
                                        uninstall: true,
                                    });
                                }))
                        })
                        .when(statusline_busy, |el| el.opacity(0.5))
                        .child("卸载桥接"),
                ),
        );

    let web_url = web_status.url.clone();
    let web_block = div()
        .w_full()
        .border_t_1()
        .border_color(palette.border_inner)
        .pt(px(12.0))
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
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("本地只读 WebUI (127.0.0.1)"),
                        )
                        .child(
                            div()
                                .rounded(px(5.0))
                                .bg(if web_status.running {
                                    palette.good_soft_bg
                                } else {
                                    palette.bg_surface
                                })
                                .px(px(6.0))
                                .py(px(1.0))
                                .text_size(px(10.5))
                                .text_color(if web_status.running {
                                    palette.text_good
                                } else {
                                    palette.text_muted
                                })
                                .child(if web_status.running {
                                    "运行中"
                                } else {
                                    "已停止"
                                }),
                        ),
                )
                .when_some(web_url, |el, url| {
                    let url_click = url.clone();
                    el.child(
                        div()
                            .id("open-webui-url")
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(palette.bg_surface)
                            .hover(move |s| s.bg(pal.bg_surface_hover))
                            .font_family(mono_font_family())
                            .text_size(px(11.5))
                            .text_color(palette.text_info)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.store
                                    .read(cx)
                                    .send(HostCommand::OpenExternalUrl(url_click.clone()));
                            }))
                            .child(format!("{url} ↗")),
                    )
                }),
        )
        .child(two_col(
            toggle_row(
                "sw-web-en",
                "启用本地只读 WebUI 服务（改端口后点击上方保存生效）",
                draft.web_server.enabled,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.web_server.enabled = !this.draft.web_server.enabled;
                    cx.notify();
                }),
            ),
            field_box(
                "WebUI 监听端口 (1–65535)",
                inputs.web_port.clone().into_any_element(),
                palette,
            ),
        ));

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
        .child(alerts_block)
        .child(statusline_block)
        .child(web_block)
}

fn render_price_row(
    view: &MainPanelView,
    idx: usize,
    row: &quota_core::model::EffectivePricingRow,
    saving: bool,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let compact = view.compact;
    let (model_width, rate_width) = price_widths(compact);
    let confirming = view.confirm_delete.as_ref() == Some(&row.model_id);
    let is_override = row.source == "override";
    let (s_bg, s_fg) = match row.source.as_str() {
        "override" | "override-file" => (palette.brand_agy_soft, palette.brand_agy_text),
        "fetched" => (palette.good_soft_bg, palette.text_good),
        _ => (palette.bg_surface, palette.text_secondary),
    };
    let edit_model = row.model_id.clone();
    let edit_in = row.input_per_m;
    let edit_cr = row.cache_read_per_m;
    let edit_out = row.output_per_m;
    let del_model = row.model_id.clone();

    div()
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
        .child(
            div()
                .flex_1()
                .min_w(px(model_width))
                .flex()
                .flex_col()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(row.display_name.clone()),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .text_color(palette.text_muted)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(row.model_id.clone()),
                )
                .when(compact, |el| {
                    el.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(s_fg)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(format!("{} · {}", row.vendor, row.source)),
                    )
                }),
        )
        .when(!compact, |el| {
            el.child(
                div()
                    .w(px(136.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(palette.text_secondary)
                            .child(row.vendor.clone()),
                    )
                    .child(
                        div()
                            .rounded(px(4.0))
                            .bg(s_bg)
                            .px(px(5.0))
                            .py(px(0.5))
                            .text_size(px(10.0))
                            .text_color(s_fg)
                            .child(row.source.clone()),
                    ),
            )
        })
        .child(rate_cell(row.input_per_m, rate_width, palette))
        .child(rate_cell(row.cache_read_per_m, rate_width, palette))
        .child(rate_cell(row.cache_write_per_m, rate_width, palette))
        .child(rate_cell(row.output_per_m, rate_width, palette))
        .child(
            div()
                .w(px(130.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(5.0))
                .child(
                    div()
                        .id(SharedString::from(format!("price-edit-{idx}")))
                        .px(px(7.0))
                        .py(px(2.5))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.bg_surface_hover))
                        .text_size(px(11.0))
                        .text_color(palette.text_primary)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_delete = None;
                            this.prefill_pricing_override(
                                &edit_model,
                                edit_in,
                                edit_cr,
                                edit_out,
                                cx,
                            );
                        }))
                        .child("编辑"),
                )
                .when(is_override, |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("price-del-{idx}")))
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(palette.danger_soft_border)
                            .bg(palette.danger_soft_bg)
                            .text_size(px(11.0))
                            .text_color(palette.text_danger)
                            .when(!saving, |el| {
                                el.cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if this.confirm_delete.as_ref() == Some(&del_model) {
                                            this.confirm_delete = None;
                                            this.store.read(cx).send(
                                                HostCommand::DeletePricingOverride {
                                                    model_id: del_model.clone(),
                                                },
                                            );
                                        } else {
                                            this.confirm_delete = Some(del_model.clone());
                                        }
                                        cx.notify();
                                    }))
                            })
                            .when(saving, |el| el.opacity(0.5))
                            .child(if confirming { "确认删除" } else { "删除" }),
                    )
                }),
        )
}

fn price_widths(compact: bool) -> (f32, f32) {
    if compact {
        (145.0, 68.0)
    } else {
        (190.0, 80.0)
    }
}

fn render_pricing_card(
    view: &MainPanelView,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let inputs = view.settings_inputs();
    let (rows, loading, preview_loading, saving, pricing_err) = {
        let s = view.store.read(cx);
        (
            s.effective_pricing.clone(),
            s.pricing_loading,
            s.pricing_preview_loading,
            s.config_writes > 0,
            s.pricing_error.clone(),
        )
    };

    let row_count = rows.len();
    let compact = view.compact;
    let (model_width, rate_width) = price_widths(compact);
    let override_form = div()
        .w_full()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette.border_inner)
        .bg(palette.bg_surface)
        .p(px(10.0))
        .flex()
        .flex_row()
        .items_end()
        .flex_wrap()
        .gap(px(8.0))
        .child(div().flex_1().min_w(px(160.0)).child(field_box(
            "模型 ID（精确或规范名）",
            inputs.override_model_id.clone().into_any_element(),
            palette,
        )))
        .child(div().w(px(110.0)).child(field_box(
            "输入 $/1M",
            inputs.override_input_per_m.clone().into_any_element(),
            palette,
        )))
        .child(div().w(px(110.0)).child(field_box(
            "缓存读 $/1M",
            inputs.override_cache_read_per_m.clone().into_any_element(),
            palette,
        )))
        .child(div().w(px(110.0)).child(field_box(
            "输出 $/1M",
            inputs.override_output_per_m.clone().into_any_element(),
            palette,
        )))
        .child(
            div()
                .id("btn-save-override")
                .h(px(32.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.brand_agy_border)
                .bg(palette.brand_agy_soft)
                .flex()
                .items_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.brand_agy_text)
                .when(!saving, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(pal.brand_agy_soft_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.submit_pricing_override(cx);
                        }))
                })
                .when(saving, |el| el.opacity(0.5))
                .child("保存自定义覆盖"),
        );

    let mut table = div()
        .w_full()
        .min_w(px(if compact { 615.0 } else { 860.0 }))
        .flex_shrink_0()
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
            .child(div().flex_1().min_w(px(model_width)).child("模型 / ID"))
            .when(!compact, |el| {
                el.child(div().w(px(136.0)).child("厂商 / 来源"))
            })
            .child(div().w(px(rate_width)).text_right().child("输入 $/M"))
            .child(div().w(px(rate_width)).text_right().child("缓存读 $/M"))
            .child(div().w(px(rate_width)).text_right().child("缓存写 $/M"))
            .child(div().w(px(rate_width)).text_right().child("输出 $/M"))
            .child(div().w(px(130.0)).text_right().child("操作")),
    );

    if loading && rows.is_empty() {
        table = table.child(
            div()
                .p(px(16.0))
                .text_size(px(12.0))
                .text_color(palette.text_secondary)
                .child("正在加载生效模型单价表…"),
        );
    } else if let Some(err) = pricing_err {
        table = table.child(
            div()
                .p(px(16.0))
                .text_size(px(12.0))
                .text_color(palette.text_danger)
                .child(format!("加载单价表失败：{err}")),
        );
    } else if rows.is_empty() {
        table = table.child(
            div()
                .p(px(16.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child("暂无模型价格记录"),
        );
    } else {
        let row_height = if compact { 66.0 } else { 50.0 };
        let height = (rows.len().min(7) as f32) * row_height;
        let rows_scroll = gpui::uniform_list(
            "pricing-rows-scroll",
            rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|idx| {
                        render_price_row(this, idx, &rows[idx], saving, &pal, cx).h(px(row_height))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .w_full()
        .h(px(height))
        .flex_shrink_0();
        table = table.child(rows_scroll);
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
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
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
                                .child("生效模型单价表 & 自定义覆盖"),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(palette.text_muted)
                                .child(format!(
                                    "共 {} 条生效模型定价 · 优先级：自定义覆盖 > 官方抓取 > 内置表",
                                    row_count
                                )),
                        ),
                )
                .child(
                    div()
                        .id("btn-check-official-pricing")
                        .h(px(30.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.brand_agy_border)
                        .bg(palette.brand_agy_soft)
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.brand_agy_text)
                        .when(!preview_loading, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(pal.brand_agy_soft_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store
                                        .read(cx)
                                        .send(HostCommand::PreviewOfficialPricing);
                                }))
                        })
                        .when(preview_loading, |el| el.opacity(0.5))
                        .child(if preview_loading {
                            "正在拉取官方定价…"
                        } else {
                            "检查官方价格更新"
                        }),
                ),
        )
        .child(override_form)
        .child(
            div()
                .id("pricing-table-x")
                .w_full()
                .overflow_x_scroll()
                .child(table),
        )
}

impl MainPanelView {
    pub fn submit_settings_save(&mut self, cx: &mut Context<Self>) {
        // Parse and validate every numeric text field explicitly so invalid drafts show a clear error.
        let fx_raw = self
            .settings_inputs()
            .usd_to_cny
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let Ok(fx) = fx_raw.parse::<f64>() else {
            self.settings_validation_error = Some("USD → CNY 汇率必须是有效数字".to_owned());
            cx.notify();
            return;
        };
        if !fx.is_finite() || fx <= 0.0 {
            self.settings_validation_error = Some("汇率必须为正数".to_owned());
            cx.notify();
            return;
        }

        let op_raw = self
            .settings_inputs()
            .pill_idle_opacity
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let Ok(opacity) = op_raw.parse::<f64>() else {
            self.settings_validation_error =
                Some("胶囊空闲不透明度必须是 0.15 至 1.0 的数字".to_owned());
            cx.notify();
            return;
        };
        if !opacity.is_finite() || !(0.15..=1.0).contains(&opacity) {
            self.settings_validation_error =
                Some("胶囊空闲不透明度必须在 0.15 至 1.0 之间".to_owned());
            cx.notify();
            return;
        }

        let thr_raw = self
            .settings_inputs()
            .low_quota_threshold
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let Ok(threshold) = thr_raw.parse::<f64>() else {
            self.settings_validation_error =
                Some("低额度提醒阈值必须是 0 至 100 的数字".to_owned());
            cx.notify();
            return;
        };
        if !threshold.is_finite() || !(0.0..=100.0).contains(&threshold) {
            self.settings_validation_error = Some("低额度提醒阈值必须在 0 至 100 之间".to_owned());
            cx.notify();
            return;
        }

        let port_raw = self
            .settings_inputs()
            .web_port
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let Ok(port) = port_raw.parse::<u16>() else {
            self.settings_validation_error = Some("WebUI 端口必须是 1 至 65535 的整数".to_owned());
            cx.notify();
            return;
        };
        if port == 0 {
            self.settings_validation_error = Some("WebUI 端口必须在 1 至 65535 之间".to_owned());
            cx.notify();
            return;
        }

        let parse_opt_monthly = |raw: &str, label: &str| -> Result<Option<f64>, String> {
            let t = raw.trim();
            if t.is_empty() {
                return Ok(None);
            }
            let n = t
                .parse::<f64>()
                .map_err(|_| format!("{label}自定义订阅月费必须是有效数字"))?;
            if !n.is_finite() || n < 0.0 {
                return Err(format!("{label}自定义订阅月费必须是非负数"));
            }
            Ok(Some(n))
        };

        let agy_custom = match parse_opt_monthly(
            self.settings_inputs().agy_custom_monthly.read(cx).value(),
            "Antigravity ",
        ) {
            Ok(v) => v,
            Err(e) => {
                self.settings_validation_error = Some(e);
                cx.notify();
                return;
            }
        };
        let cdx_custom = match parse_opt_monthly(
            self.settings_inputs().codex_custom_monthly.read(cx).value(),
            "Codex ",
        ) {
            Ok(v) => v,
            Err(e) => {
                self.settings_validation_error = Some(e);
                cx.notify();
                return;
            }
        };

        self.draft.usd_to_cny = fx;
        self.draft.desktop.pill_idle_opacity = opacity;
        self.draft.alerts.low_quota_threshold_pct = threshold;
        self.draft.web_server.port = port;
        self.draft.antigravity.custom_monthly_usd = agy_custom;
        self.draft.codex.custom_monthly_usd = cdx_custom;
        self.settings_validation_error = None;

        self.submitted = Some((self.draft.clone(), self.numeric_inputs(cx)));
        self.store.read(cx).send(HostCommand::SaveFullConfig {
            base: Box::new(self.draft_base.clone()),
            edited: Box::new(self.draft.clone()),
        });
        cx.notify();
    }

    pub fn prefill_pricing_override(
        &mut self,
        model_id: &str,
        input_per_m: f64,
        cache_read_per_m: f64,
        output_per_m: f64,
        cx: &mut Context<Self>,
    ) {
        self.settings_inputs()
            .override_model_id
            .update(cx, |i, cx| i.set_value(model_id.to_owned(), cx));
        self.settings_inputs()
            .override_input_per_m
            .update(cx, |i, cx| i.set_value(format!("{input_per_m}"), cx));
        self.settings_inputs()
            .override_cache_read_per_m
            .update(cx, |i, cx| i.set_value(format!("{cache_read_per_m}"), cx));
        self.settings_inputs()
            .override_output_per_m
            .update(cx, |i, cx| i.set_value(format!("{output_per_m}"), cx));
        cx.notify();
    }

    pub fn submit_pricing_override(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).config_writes > 0 || self.store.read(cx).pricing_preview.is_some() {
            return;
        }
        let model_id = self
            .settings_inputs()
            .override_model_id
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if model_id.is_empty() {
            self.store.update(cx, |s, cx| {
                s.set_notice("请先填写需要覆盖的模型 ID", true);
                cx.notify();
            });
            return;
        }
        let parse_rate = |raw: &str, label: &str| -> Result<f64, String> {
            let n = raw
                .trim()
                .parse::<f64>()
                .map_err(|_| format!("{label}必须是有效数字"))?;
            if !n.is_finite() || !(0.0..1000.0).contains(&n) {
                return Err(format!("{label}必须在 [0, 1000) 范围内"));
            }
            Ok(n)
        };
        let input = match parse_rate(
            self.settings_inputs().override_input_per_m.read(cx).value(),
            "输入单价",
        ) {
            Ok(v) => v,
            Err(e) => {
                self.store.update(cx, |s, cx| {
                    s.set_notice(e, true);
                    cx.notify();
                });
                return;
            }
        };
        let cache_read = match parse_rate(
            self.settings_inputs()
                .override_cache_read_per_m
                .read(cx)
                .value(),
            "缓存读单价",
        ) {
            Ok(v) => v,
            Err(e) => {
                self.store.update(cx, |s, cx| {
                    s.set_notice(e, true);
                    cx.notify();
                });
                return;
            }
        };
        let output = match parse_rate(
            self.settings_inputs()
                .override_output_per_m
                .read(cx)
                .value(),
            "输出单价",
        ) {
            Ok(v) => v,
            Err(e) => {
                self.store.update(cx, |s, cx| {
                    s.set_notice(e, true);
                    cx.notify();
                });
                return;
            }
        };

        self.store.read(cx).send(HostCommand::SavePricingOverride {
            model_id,
            override_price: PriceOverrideEdit {
                input_per_m: input,
                cache_read_per_m: cache_read,
                output_per_m: output,
            },
        });
    }
}

fn two_col(left: impl IntoElement, right: impl IntoElement) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(14.0))
        .child(div().flex_1().min_w_0().child(left))
        .child(div().flex_1().min_w_0().child(right))
}

fn field_box(label: &'static str, control: AnyElement, palette: &ThemePalette) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(label),
        )
        .child(control)
}

fn toggle_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    palette: &ThemePalette,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Div {
    div()
        .w_full()
        .rounded(px(9.0))
        .border_1()
        .border_color(palette.border_inner)
        .bg(palette.bg_surface)
        .px(px(11.0))
        .py(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(palette.text_primary)
                .child(label),
        )
        .child(render_toggle_switch(id, checked, false, palette, on_toggle))
}

fn rate_cell(rate: f64, width: f32, palette: &ThemePalette) -> gpui::Div {
    div()
        .w(px(width))
        .text_right()
        .font_family(mono_font_family())
        .text_size(px(11.5))
        .text_color(palette.text_primary)
        .child(format_rate_per_m(rate))
}
