pub mod overview;
pub mod pricing_modal;
pub mod providers;
pub mod radar;
pub mod settings;

use gpui::{
    canvas, div, img, point, prelude::*, px, AnyElement, Bounds, Context, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, KeyDownEvent, ObjectFit, PathBuilder, Pixels, SharedString,
    Window,
};
use quota_core::model::{CurrencyMode, ProviderId, ServiceTier};
use quota_core::AppConfig;

use crate::assets::{embedded_image, APP_ICON_PATH};
use crate::format::format_date_time;
use crate::state::{HostCommand, Preference, QuotaStore};
use crate::theme::{mono_font_family, ui_font_family, ResolvedTheme, ThemePalette};
use crate::views::components::text_input::{TextInput, TextInputEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTab {
    Overview,
    Radar,
    Providers,
    Settings,
}

impl PanelTab {
    pub fn title(self) -> &'static str {
        match self {
            PanelTab::Overview => "双平台总览",
            PanelTab::Radar => "防降额雷达 & 防限速监控",
            PanelTab::Providers => "平台窗口、模型与会话明细",
            PanelTab::Settings => "价格表管理与系统设置",
        }
    }

    pub fn nav_label(self) -> &'static str {
        match self {
            PanelTab::Overview => "总览",
            PanelTab::Radar => "防降额 & 防限速",
            PanelTab::Providers => "平台与会话明细",
            PanelTab::Settings => "价格表与设置",
        }
    }

    pub fn nav_sub(self) -> &'static str {
        match self {
            PanelTab::Overview => "Overview",
            PanelTab::Radar => "Radar & TPS",
            PanelTab::Providers => "Windows & Sessions",
            PanelTab::Settings => "Pricing & Settings",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapacityRightMetric {
    Tokens,
    UnitPrice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeatmapRange {
    Days90,
    Days180,
    Days365,
}

impl HeatmapRange {
    pub fn days(self) -> i64 {
        match self {
            HeatmapRange::Days90 => 90,
            HeatmapRange::Days180 => 180,
            HeatmapRange::Days365 => 365,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HeatmapRange::Days90 => "90 天",
            HeatmapRange::Days180 => "180 天",
            HeatmapRange::Days365 => "365 天",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionOrder {
    Cost,
    Tokens,
    Recent,
}

impl SessionOrder {
    pub fn as_value(self) -> &'static str {
        match self {
            SessionOrder::Cost => "cost",
            SessionOrder::Tokens => "tokens",
            SessionOrder::Recent => "recent",
        }
    }

    pub fn from_value(v: &str) -> Self {
        match v {
            "tokens" => SessionOrder::Tokens,
            "recent" => SessionOrder::Recent,
            _ => SessionOrder::Cost,
        }
    }
}

pub struct SettingsInputs {
    pub usd_to_cny: Entity<TextInput>,
    pub global_hotkey: Entity<TextInput>,
    pub pill_idle_opacity: Entity<TextInput>,
    pub agy_custom_monthly: Entity<TextInput>,
    pub codex_custom_monthly: Entity<TextInput>,
    pub codex_home: Entity<TextInput>,
    pub agy_cli_dir: Entity<TextInput>,
    pub agy_app_dir: Entity<TextInput>,
    pub low_quota_threshold: Entity<TextInput>,
    pub web_port: Entity<TextInput>,
    pub override_model_id: Entity<TextInput>,
    pub override_input_per_m: Entity<TextInput>,
    pub override_cache_read_per_m: Entity<TextInput>,
    pub override_output_per_m: Entity<TextInput>,
}

pub struct MainPanelView {
    pub store: Entity<QuotaStore>,
    pub focus_handle: FocusHandle,
    pub active_tab: PanelTab,
    scroll: [gpui::ScrollHandle; 4],
    pub(crate) compact: bool,
    pub open_select: Option<SharedString>,
    // Tab 1: Overview
    trend: Entity<overview::SpendingTrend>,
    // Tab 2: Radar & TPS
    pub radar_provider: ProviderId,
    pub capacity_right_metric: CapacityRightMetric,
    pub heatmap_range: HeatmapRange,
    radar_plots: radar::RadarPlots,
    pub expanded_cycle_key: Option<String>,
    pub(crate) cycle_list: gpui::ListState,
    pub tps_model_id: Option<String>,
    pub tps_tier: Option<ServiceTier>,
    // Tab 3: Providers & Sessions
    pub providers_tab_provider: ProviderId,
    pub expanded_model_key: Option<String>,
    pub session_order: SessionOrder,
    session_search_input: Option<Entity<TextInput>>,
    pub session_search_query: String,
    pub expanded_session_id: Option<String>,
    pub session_page_cursors: Vec<Option<String>>,
    pub session_page_index: usize,
    pub session_revision: Option<u64>,
    // Tab 4: Settings & Pricing
    pub draft_base: AppConfig,
    pub draft: AppConfig,
    pub draft_config_revision: u64,
    pub last_seen_save_id: u64,
    submitted: Option<(AppConfig, Vec<String>)>,
    pub confirm_delete: Option<String>,
    input_theme: String,
    settings_inputs: Option<SettingsInputs>,
    pub settings_validation_error: Option<String>,
}

impl MainPanelView {
    pub fn new(store: Entity<QuotaStore>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |this, store, cx| {
            let (rev, save_id) = {
                let s = store.read(cx);
                (s.config_revision, s.last_full_config_save_id)
            };
            if save_id != this.last_seen_save_id {
                let latest = store.read(cx).config.clone();
                this.last_seen_save_id = save_id;
                this.finish_settings_save(&latest, rev, cx);
            } else if rev != this.draft_config_revision && !this.is_draft_dirty(cx) {
                let latest = store.read(cx).config.clone();
                this.reset_draft_from(&latest, rev, cx);
            }
            if store.read(cx).main_panel_visible {
                this.refresh_open_session(cx);
                cx.notify();
            }
        })
        .detach();

        let (initial_cfg, initial_rev, initial_save_id) = {
            let s = store.read(cx);
            (
                s.config.clone(),
                s.config_revision,
                s.last_full_config_save_id,
            )
        };

        let focus_handle = cx.focus_handle();
        Self {
            trend: cx.new(|cx| overview::SpendingTrend::new(store.clone(), cx)),
            store,
            focus_handle,
            active_tab: PanelTab::Overview,
            scroll: std::array::from_fn(|_| gpui::ScrollHandle::new()),
            compact: false,
            open_select: None,
            radar_provider: ProviderId::Antigravity,
            capacity_right_metric: CapacityRightMetric::Tokens,
            heatmap_range: HeatmapRange::Days180,
            radar_plots: Default::default(),
            expanded_cycle_key: None,
            cycle_list: gpui::ListState::new(0, gpui::ListAlignment::Top, px(80.0)),
            tps_model_id: None,
            tps_tier: None,
            providers_tab_provider: ProviderId::Antigravity,
            expanded_model_key: None,
            session_order: SessionOrder::Cost,
            session_search_input: None,
            session_search_query: String::new(),
            expanded_session_id: None,
            session_page_cursors: vec![None],
            session_page_index: 0,
            session_revision: None,
            draft_base: initial_cfg.clone(),
            draft: initial_cfg,
            draft_config_revision: initial_rev,
            last_seen_save_id: initial_save_id,
            submitted: None,
            confirm_delete: None,
            input_theme: String::new(),
            settings_inputs: None,
            settings_validation_error: None,
        }
    }

    pub fn release_caches(&mut self, cx: &mut Context<Self>) {
        self.radar_plots = Default::default();
        self.session_revision = None;
        self.store.update(cx, |store, _| {
            // Discard late responses from the destroyed window. The next
            // visible provider tab refreshes the selected session and page.
            store.alloc_request_id();
            if !store.pricing_loading {
                store.effective_pricing = Default::default();
                store.pricing_revision = None;
            }
        });
    }

    pub fn attach_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab == PanelTab::Settings {
            self.ensure_pricing(cx);
        }
        let focus_for_act = self.focus_handle.clone();
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() && !focus_for_act.is_focused(window) {
                // Keep focus on active inputs if already inside; otherwise focus root for hotkeys.
                if window.focused(cx).is_none() {
                    window.focus(&focus_for_act);
                }
            }
        })
        .detach();
    }

    pub fn is_draft_dirty(&self, cx: &gpui::App) -> bool {
        if self.draft != self.draft_base {
            return true;
        }
        let Some(i) = &self.settings_inputs else {
            return false;
        };
        let base = &self.draft_base;
        i.agy_custom_monthly.read(cx).value().trim()
            != base
                .antigravity
                .custom_monthly_usd
                .map(|n| n.to_string())
                .unwrap_or_default()
            || i.codex_custom_monthly.read(cx).value().trim()
                != base
                    .codex
                    .custom_monthly_usd
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            || i.usd_to_cny.read(cx).value().trim() != format!("{}", base.usd_to_cny)
            || i.pill_idle_opacity.read(cx).value().trim()
                != base.desktop.pill_idle_opacity.to_string()
            || i.low_quota_threshold.read(cx).value().trim()
                != format!("{}", base.alerts.low_quota_threshold_pct)
            || i.web_port.read(cx).value().trim() != format!("{}", base.web_server.port)
    }

    fn numeric_inputs(&self, cx: &gpui::App) -> Vec<String> {
        let i = self.settings_inputs();
        [
            &i.usd_to_cny,
            &i.pill_idle_opacity,
            &i.low_quota_threshold,
            &i.web_port,
            &i.agy_custom_monthly,
            &i.codex_custom_monthly,
        ]
        .iter()
        .map(|field| field.read(cx).value().to_owned())
        .collect()
    }

    fn finish_settings_save(&mut self, latest: &AppConfig, rev: u64, cx: &mut Context<Self>) {
        if let Some((submitted, raw)) = self.submitted.take()
            && (self.draft != submitted || self.numeric_inputs(cx) != raw)
        {
            // Advance only the baseline for edits typed while the write was in flight.
            let mut rebased = latest.clone();
            if quota_core::config::merge_config_edit(&mut rebased, &submitted, &self.draft).is_ok()
            {
                self.draft = rebased;
            }
            self.draft_base = latest.clone();
            self.draft_config_revision = rev;
            return;
        }
        self.reset_draft_from(latest, rev, cx);
    }

    pub fn reset_draft_from(&mut self, cfg: &AppConfig, rev: u64, cx: &mut Context<Self>) {
        self.submitted = None;
        self.draft_base = cfg.clone();
        self.draft = cfg.clone();
        self.draft_config_revision = rev;
        self.settings_validation_error = None;
        if let Some(inputs) = &self.settings_inputs {
            sync_inputs_from_config(inputs, cfg, cx);
        }
    }

    pub fn sync_input_themes(&self, theme_pref: &str, cx: &mut Context<Self>) {
        if let Some(search) = &self.session_search_input {
            search.update(cx, |i, _| i.set_theme_preference(theme_pref));
        }
        let Some(inputs) = &self.settings_inputs else {
            return;
        };
        let all = [
            &inputs.usd_to_cny,
            &inputs.global_hotkey,
            &inputs.pill_idle_opacity,
            &inputs.agy_custom_monthly,
            &inputs.codex_custom_monthly,
            &inputs.codex_home,
            &inputs.agy_cli_dir,
            &inputs.agy_app_dir,
            &inputs.low_quota_threshold,
            &inputs.web_port,
            &inputs.override_model_id,
            &inputs.override_input_per_m,
            &inputs.override_cache_read_per_m,
            &inputs.override_output_per_m,
        ];
        for input in all {
            input.update(cx, |i, _| i.set_theme_preference(theme_pref));
        }
    }

    pub fn is_select_open(&self, key: &str) -> bool {
        self.open_select.as_ref().is_some_and(|s| s.as_ref() == key)
    }

    pub fn toggle_select(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let k = SharedString::from(key);
        if self.open_select.as_ref() == Some(&k) {
            self.open_select = None;
        } else {
            self.open_select = Some(k);
        }
        cx.notify();
    }

    pub fn close_select(&mut self, cx: &mut Context<Self>) {
        if self.open_select.is_some() {
            self.open_select = None;
            cx.notify();
        }
    }

    pub(crate) fn settings_inputs(&self) -> &SettingsInputs {
        self.settings_inputs
            .as_ref()
            .expect("settings tab initializes inputs before rendering")
    }

    pub fn set_tab(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        if tab == PanelTab::Providers && self.session_search_input.is_none() {
            let session_search_input =
                cx.new(|cx| TextInput::new(cx, "", "按标题 / 模型 / 会话 ID 筛选..."));
            cx.subscribe(&session_search_input, |this, _, ev: &TextInputEvent, cx| {
                if let TextInputEvent::Change(val) = ev {
                    this.session_search_query = val.clone();
                    cx.notify();
                }
            })
            .detach();

            self.session_search_input = Some(session_search_input);
            self.input_theme.clear();
        }
        if tab == PanelTab::Settings && self.settings_inputs.is_none() {
            let inputs = build_settings_inputs(&self.draft, cx);
            wire_settings_input_subscriptions(&inputs, cx);
            self.settings_inputs = Some(inputs);
            self.input_theme.clear();
        }
        if tab != PanelTab::Radar {
            self.radar_plots = Default::default();
        }
        self.active_tab = tab;
        self.open_select = None;
        self.confirm_delete = None;
        self.refresh_open_session(cx);
        if tab == PanelTab::Settings {
            self.ensure_pricing(cx);
        }
        cx.notify();
    }

    fn ensure_pricing(&self, cx: &mut Context<Self>) {
        let need = self.store.update(cx, |s, _| {
            if (s.pricing_revision.is_none() || s.pricing_error.is_some()) && !s.pricing_loading {
                s.pricing_loading = true;
                true
            } else {
                false
            }
        });
        if need {
            self.store.read(cx).send(HostCommand::LoadEffectivePricing);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "tab" {
            cx.stop_propagation();
            if self.store.read(cx).pricing_preview.is_none() {
                if event.keystroke.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
            }
        } else if key.eq_ignore_ascii_case("escape") {
            let had_modal = self.store.read(cx).pricing_preview.is_some();
            if had_modal {
                self.store.update(cx, |s, cx| {
                    s.pricing_preview = None;
                    cx.notify();
                });
            } else if self.confirm_delete.take().is_some() {
                cx.notify();
            } else if self.open_select.is_some() {
                self.close_select(cx);
            }
        } else if key.eq_ignore_ascii_case("r")
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
        {
            self.store.read(cx).send(HostCommand::ForceRefresh);
        }
    }
}

impl Focusable for MainPanelView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MainPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            theme_pref,
            currency,
            refreshing,
            snapshot,
            last_error,
            panel_notice,
            pricing_preview,
            pricing_applying,
        ) = {
            let store = self.store.read(cx);
            (
                store.config.desktop.theme.clone(),
                store.active_currency(),
                store.refreshing,
                store.snapshot.clone(),
                store
                    .save_error
                    .clone()
                    .or_else(|| store.web_error.clone())
                    .or_else(|| store.last_error.clone()),
                store.panel_notice.clone(),
                store.pricing_preview.clone(),
                store.pricing_applying,
            )
        };

        if self.input_theme != theme_pref {
            self.sync_input_themes(&theme_pref, cx);
            self.input_theme.clone_from(&theme_pref);
        }
        let theme_kind = ResolvedTheme::resolve(&theme_pref, window.appearance());
        let palette = ThemePalette::for_theme(theme_kind);
        let pal = palette;
        let vm = snapshot.as_ref().map(|s| s.dashboard.as_ref());

        // Sidebar
        let panel_width = window.viewport_size().width;
        self.compact = panel_width < px(1180.0);
        let sidebar = render_sidebar(self.active_tab, vm, self.compact, &palette, cx);

        // Top action bar
        let top_bar = render_top_bar(self.active_tab, currency, refreshing, &palette, cx);

        // Main scrollable content body
        let mut body = div()
            .id(SharedString::from(format!(
                "main-panel-scroll-{:?}",
                self.active_tab
            )))
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll[self.active_tab as usize])
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(14.0));

        if let Some(warning) = vm.and_then(|d| d.pricing_warning.as_ref()) {
            body = body.child(
                div()
                    .w_full()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(palette.warn_soft_border)
                    .bg(palette.warn_soft_bg)
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(palette.text_warn)
                    .child(format!("价格表提醒：{warning}")),
            );
        }

        let mut messages = div().w_full().flex_shrink_0().flex().flex_col();
        if let Some(notice) = panel_notice {
            let store_dismiss = self.store.clone();
            let (bg, border, fg) = if notice.is_error {
                (
                    palette.danger_soft_bg,
                    palette.danger_soft_border,
                    palette.text_danger,
                )
            } else {
                (
                    palette.good_soft_bg,
                    palette.good_soft_border,
                    palette.text_good,
                )
            };
            messages = messages.child(
                div()
                    .w_full()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .px(px(12.0))
                    .py(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(div().text_size(px(12.0)).text_color(fg).child(notice.text))
                    .child(
                        div()
                            .id("dismiss-notice")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .text_size(px(11.5))
                            .text_color(fg)
                            .hover(move |s| s.bg(pal.bg_surface_hover))
                            .on_click(move |_, _, cx| {
                                store_dismiss.update(cx, |s, cx| {
                                    s.clear_notice();
                                    cx.notify();
                                });
                            })
                            .child("✕"),
                    ),
            );
        }

        if let Some(err) = last_error {
            messages = messages.child(
                div()
                    .w_full()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(palette.danger_soft_border)
                    .bg(palette.danger_soft_bg)
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(palette.text_danger)
                    .child(err),
            );
        }

        let tab_body: AnyElement = match (self.active_tab, snapshot.as_ref()) {
            (_, None) => div()
                .w_full()
                .py(px(48.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(palette.text_secondary)
                .child("正在加载本地账本与额度快照…")
                .into_any_element(),
            (PanelTab::Overview, Some(d)) => overview::render_overview_tab(
                self,
                &d.dashboard,
                currency,
                panel_width,
                &palette,
                cx,
            ),
            (PanelTab::Radar, Some(d)) => radar::render_radar_tab(self, d, currency, &palette, cx),
            (PanelTab::Providers, Some(d)) => {
                providers::render_providers_tab(self, &d.dashboard, currency, &palette, cx)
            }
            (PanelTab::Settings, Some(d)) => {
                settings::render_settings_tab(self, &d.dashboard, &palette, cx)
            }
        };

        body = body.child(tab_body);

        let right_col = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(top_bar)
            .child(messages)
            .when(self.active_tab == PanelTab::Settings, |col| {
                col.when_some(settings::render_save_bar(self, &palette, cx), |c, bar| {
                    c.child(bar)
                })
            })
            .child(body);

        let mut root = div()
            .id("main-panel-root")
            .relative()
            .size_full()
            .bg(palette.bg_app)
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .flex()
            .flex_row()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_click(cx.listener(|this, _, _, cx| {
                this.close_select(cx);
                if this.confirm_delete.take().is_some() {
                    cx.notify();
                }
            }))
            .child(sidebar)
            .child(right_col);

        if let Some(report) = pricing_preview {
            root = root.child(pricing_modal::render_pricing_diff_modal(
                report,
                pricing_applying,
                &palette,
                cx,
            ));
        }

        root
    }
}

fn render_sidebar(
    active: PanelTab,
    vm: Option<&quota_core::model::DashboardViewModel>,
    compact: bool,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;
    let tabs = [
        PanelTab::Overview,
        PanelTab::Radar,
        PanelTab::Providers,
        PanelTab::Settings,
    ];

    let mut nav = div().flex().flex_col().gap(px(5.0)).flex_1();
    for tab in tabs {
        let is_active = tab == active;
        let id = SharedString::from(format!("nav-{tab:?}"));
        let icon_color = if is_active {
            palette.brand_agy_text
        } else {
            palette.text_secondary
        };
        nav = nav.child(
            div()
                .id(id)
                .relative()
                .w_full()
                .pl(px(12.0))
                .pr(px(10.0))
                .py(px(9.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(if is_active {
                    palette.brand_agy_border
                } else {
                    gpui::transparent_black()
                })
                .bg(if is_active {
                    palette.brand_agy_soft
                } else {
                    gpui::transparent_black()
                })
                .cursor_pointer()
                .hover(move |s| {
                    if is_active {
                        s.bg(pal.brand_agy_soft_hover)
                    } else {
                        s.bg(pal.bg_surface_hover)
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_tab(tab, cx);
                }))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .when(is_active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .top(px(10.0))
                            .bottom(px(10.0))
                            .w(px(3.0))
                            .rounded_full()
                            .bg(palette.brand_agy),
                    )
                })
                .child(render_nav_icon(tab, icon_color))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(if is_active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_active {
                                    palette.brand_agy_text
                                } else {
                                    palette.text_primary
                                })
                                .child(tab.nav_label()),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(if is_active {
                                    palette.brand_agy_text
                                } else {
                                    palette.text_muted
                                })
                                .child(tab.nav_sub()),
                        ),
                ),
        );
    }

    let catalog = vm
        .map(|d| d.catalog_date.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("—");
    let updated = vm
        .map(|d| format_date_time(d.generated_at_ms))
        .unwrap_or_else(|| "—".to_owned());

    div()
        .w(px(if compact { 184.0 } else { 236.0 }))
        .flex_shrink_0()
        .h_full()
        .bg(palette.bg_sidebar)
        .border_r_1()
        .border_color(palette.border_subtle)
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(14.0))
        // Brand
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(4.0))
                .py(px(4.0))
                .child(
                    img(embedded_image(APP_ICON_PATH))
                        .size(px(28.0))
                        .rounded(px(7.0))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.text_primary)
                                .child("AI Quota"),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.text_muted)
                                .child("本地只读 Token 监控"),
                        ),
                ),
        )
        // Nav
        .child(nav)
        // Footer
        .child(
            div()
                .rounded(px(10.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .text_size(px(10.5))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w(px(6.5))
                                .h(px(6.5))
                                .rounded_full()
                                .bg(palette.tone_good),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_good)
                                .child("本地只读账本"),
                        ),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_color(palette.text_secondary)
                        .child(format!("价格表版本：{catalog}")),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_color(palette.text_muted)
                        .child(format!("更新：{updated}")),
                ),
        )
}

fn render_nav_icon(tab: PanelTab, color: Hsla) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window, _cx| {
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let stroke = px(1.55);
            let p = |x: f32, y: f32| point(px(ox + x), px(oy + y));

            match tab {
                PanelTab::Overview => {
                    // Minimal 3-bar analytics icon
                    let mut b = PathBuilder::stroke(stroke);
                    b.move_to(p(2.5, 13.5));
                    b.line_to(p(13.5, 13.5));
                    b.move_to(p(4.5, 13.5));
                    b.line_to(p(4.5, 8.5));
                    b.move_to(p(8.0, 13.5));
                    b.line_to(p(8.0, 4.0));
                    b.move_to(p(11.5, 13.5));
                    b.line_to(p(11.5, 6.5));
                    if let Ok(path) = b.build() {
                        window.paint_path(path, color);
                    }
                }
                PanelTab::Radar => {
                    // Pulse / trend activity line
                    let mut b = PathBuilder::stroke(stroke);
                    b.move_to(p(1.5, 9.0));
                    b.line_to(p(4.5, 9.0));
                    b.line_to(p(6.5, 4.0));
                    b.line_to(p(9.5, 12.5));
                    b.line_to(p(11.5, 7.5));
                    b.line_to(p(14.5, 7.5));
                    if let Ok(path) = b.build() {
                        window.paint_path(path, color);
                    }
                }
                PanelTab::Providers => {
                    // Stacked layers icon
                    let mut b = PathBuilder::stroke(stroke);
                    b.move_to(p(8.0, 2.5));
                    b.line_to(p(14.0, 5.8));
                    b.line_to(p(8.0, 9.0));
                    b.line_to(p(2.0, 5.8));
                    b.line_to(p(8.0, 2.5));
                    b.move_to(p(2.5, 8.8));
                    b.line_to(p(8.0, 11.8));
                    b.line_to(p(13.5, 8.8));
                    b.move_to(p(2.5, 11.6));
                    b.line_to(p(8.0, 14.5));
                    b.line_to(p(13.5, 11.6));
                    if let Ok(path) = b.build() {
                        window.paint_path(path, color);
                    }
                }
                PanelTab::Settings => {
                    // Minimal 3-row sliders icon
                    let mut b = PathBuilder::stroke(stroke);
                    b.move_to(p(2.0, 4.0));
                    b.line_to(p(14.0, 4.0));
                    b.move_to(p(2.0, 8.0));
                    b.line_to(p(14.0, 8.0));
                    b.move_to(p(2.0, 12.0));
                    b.line_to(p(14.0, 12.0));
                    if let Ok(path) = b.build() {
                        window.paint_path(path, color);
                    }
                    for (kx, ky) in [(5.5, 4.0), (10.5, 8.0), (6.5, 12.0)] {
                        let r = px(2.0);
                        window.paint_quad(
                            gpui::fill(
                                Bounds {
                                    origin: point(px(ox + kx) - r, px(oy + ky) - r),
                                    size: gpui::size(r * 2.0, r * 2.0),
                                },
                                color,
                            )
                            .corner_radii(r),
                        );
                    }
                }
            }
        },
    )
    .w(px(16.0))
    .h(px(16.0))
    .flex_shrink_0()
    .into_any_element()
}

fn render_top_bar(
    active: PanelTab,
    currency: CurrencyMode,
    refreshing: bool,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> gpui::Div {
    let pal = *palette;

    let currency_seg = |mode: CurrencyMode, label: &'static str| {
        let is_on = currency == mode;
        div()
            .id(SharedString::from(format!("panel-cur-{mode:?}")))
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if is_on {
                pal.brand_agy_soft
            } else {
                gpui::transparent_black()
            })
            .text_size(px(11.5))
            .font_weight(if is_on {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(if is_on {
                pal.brand_agy_text
            } else {
                pal.text_secondary
            })
            .hover(move |s| {
                if is_on {
                    s.bg(pal.brand_agy_soft_hover)
                } else {
                    s.bg(pal.bg_surface_hover).text_color(pal.text_primary)
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| {
                    s.currency_override = Some(mode);
                    cx.notify();
                });
            }))
            .child(label)
    };

    div()
        .w_full()
        .h(px(56.0))
        .flex_shrink_0()
        .px(px(20.0))
        .border_b_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_sidebar)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(active.title()),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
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
                        .child(currency_seg(CurrencyMode::Both, "双币"))
                        .child(currency_seg(CurrencyMode::Usd, "USD"))
                        .child(currency_seg(CurrencyMode::Cny, "CNY")),
                )
                .child(
                    div()
                        .id("panel-theme-btn")
                        .h(px(29.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_card)
                        .hover(move |s| s.bg(pal.bg_surface_hover).border_color(pal.border_strong))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(palette.text_primary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store
                                .read(cx)
                                .send(HostCommand::ChangePreference(Preference::CycleTheme));
                        }))
                        .child(if palette.is_light { "浅色" } else { "深色" }),
                )
                .child(
                    div()
                        .id("panel-refresh-btn")
                        .h(px(29.0))
                        .px(px(11.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.brand_agy_border)
                        .bg(palette.brand_agy_soft)
                        .hover(move |s| s.bg(pal.brand_agy_soft_hover))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.brand_agy_text)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store.read(cx).send(HostCommand::ForceRefresh);
                        }))
                        .child(if refreshing {
                            "刷新中…"
                        } else {
                            "立即刷新"
                        }),
                ),
        )
}

fn build_settings_inputs(cfg: &AppConfig, cx: &mut Context<MainPanelView>) -> SettingsInputs {
    let opt_num = |v: Option<f64>| v.map(|n| format!("{n}")).unwrap_or_default();
    let opt_path = |p: &Option<std::path::PathBuf>| {
        p.as_ref()
            .map(|pb| pb.display().to_string())
            .unwrap_or_default()
    };
    SettingsInputs {
        usd_to_cny: cx
            .new(|cx| TextInput::new(cx, format!("{}", cfg.usd_to_cny), "7.25").with_mono(true)),
        global_hotkey: cx.new(|cx| {
            TextInput::new(cx, cfg.desktop.global_hotkey.clone(), "Alt+Shift+Q").with_mono(true)
        }),
        pill_idle_opacity: cx.new(|cx| {
            TextInput::new(cx, cfg.desktop.pill_idle_opacity.to_string(), "0.72").with_mono(true)
        }),
        agy_custom_monthly: cx.new(|cx| {
            TextInput::new(cx, opt_num(cfg.antigravity.custom_monthly_usd), "19.99").with_mono(true)
        }),
        codex_custom_monthly: cx.new(|cx| {
            TextInput::new(cx, opt_num(cfg.codex.custom_monthly_usd), "20.00").with_mono(true)
        }),
        codex_home: cx.new(|cx| {
            TextInput::new(cx, opt_path(&cfg.codex.codex_home), "留空使用默认 ~/.codex")
                .with_mono(true)
        }),
        agy_cli_dir: cx.new(|cx| {
            TextInput::new(
                cx,
                opt_path(&cfg.antigravity.cli_dir),
                "留空自动探测 AGY CLI 目录",
            )
            .with_mono(true)
        }),
        agy_app_dir: cx.new(|cx| {
            TextInput::new(
                cx,
                opt_path(&cfg.antigravity.app_dir),
                "留空自动探测 AGY App 目录",
            )
            .with_mono(true)
        }),
        low_quota_threshold: cx.new(|cx| {
            TextInput::new(cx, format!("{}", cfg.alerts.low_quota_threshold_pct), "15")
                .with_mono(true)
        }),
        web_port: cx.new(|cx| {
            TextInput::new(cx, format!("{}", cfg.web_server.port), "37821").with_mono(true)
        }),
        override_model_id: cx
            .new(|cx| TextInput::new(cx, "", "如 gpt-5.4 / gemini-3.1-pro").with_mono(true)),
        override_input_per_m: cx.new(|cx| TextInput::new(cx, "", "输入 $/1M").with_mono(true)),
        override_cache_read_per_m: cx
            .new(|cx| TextInput::new(cx, "", "缓存读 $/1M").with_mono(true)),
        override_output_per_m: cx.new(|cx| TextInput::new(cx, "", "输出 $/1M").with_mono(true)),
    }
}

fn sync_inputs_from_config(
    inputs: &SettingsInputs,
    cfg: &AppConfig,
    cx: &mut Context<MainPanelView>,
) {
    let opt_num = |v: Option<f64>| v.map(|n| format!("{n}")).unwrap_or_default();
    let opt_path = |p: &Option<std::path::PathBuf>| {
        p.as_ref()
            .map(|pb| pb.display().to_string())
            .unwrap_or_default()
    };
    inputs
        .usd_to_cny
        .update(cx, |i, cx| i.set_value(format!("{}", cfg.usd_to_cny), cx));
    inputs.global_hotkey.update(cx, |i, cx| {
        i.set_value(cfg.desktop.global_hotkey.clone(), cx)
    });
    inputs.pill_idle_opacity.update(cx, |i, cx| {
        i.set_value(cfg.desktop.pill_idle_opacity.to_string(), cx)
    });
    inputs.agy_custom_monthly.update(cx, |i, cx| {
        i.set_value(opt_num(cfg.antigravity.custom_monthly_usd), cx)
    });
    inputs.codex_custom_monthly.update(cx, |i, cx| {
        i.set_value(opt_num(cfg.codex.custom_monthly_usd), cx)
    });
    inputs
        .codex_home
        .update(cx, |i, cx| i.set_value(opt_path(&cfg.codex.codex_home), cx));
    inputs.agy_cli_dir.update(cx, |i, cx| {
        i.set_value(opt_path(&cfg.antigravity.cli_dir), cx)
    });
    inputs.agy_app_dir.update(cx, |i, cx| {
        i.set_value(opt_path(&cfg.antigravity.app_dir), cx)
    });
    inputs.low_quota_threshold.update(cx, |i, cx| {
        i.set_value(format!("{}", cfg.alerts.low_quota_threshold_pct), cx)
    });
    inputs.web_port.update(cx, |i, cx| {
        i.set_value(format!("{}", cfg.web_server.port), cx)
    });
}

fn wire_settings_input_subscriptions(inputs: &SettingsInputs, cx: &mut Context<MainPanelView>) {
    cx.subscribe(&inputs.usd_to_cny, |this, _, ev: &TextInputEvent, cx| {
        if let TextInputEvent::Change(val) = ev {
            if let Ok(n) = val.trim().parse::<f64>()
                && n.is_finite()
                && n > 0.0
            {
                this.draft.usd_to_cny = n;
            }
            cx.notify();
        }
    })
    .detach();
    cx.subscribe(&inputs.global_hotkey, |this, _, ev: &TextInputEvent, cx| {
        if let TextInputEvent::Change(val) = ev {
            this.draft.desktop.global_hotkey = val.clone();
            cx.notify();
        }
    })
    .detach();
    cx.subscribe(
        &inputs.pill_idle_opacity,
        |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Change(val) = ev {
                if let Ok(n) = val.trim().parse::<f64>()
                    && n.is_finite()
                {
                    this.draft.desktop.pill_idle_opacity = n.clamp(0.15, 1.0);
                }
                cx.notify();
            }
        },
    )
    .detach();
    cx.subscribe(
        &inputs.agy_custom_monthly,
        |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Change(val) = ev {
                let t = val.trim();
                this.draft.antigravity.custom_monthly_usd = if t.is_empty() {
                    None
                } else {
                    t.parse::<f64>().ok()
                };
                cx.notify();
            }
        },
    )
    .detach();
    cx.subscribe(
        &inputs.codex_custom_monthly,
        |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Change(val) = ev {
                let t = val.trim();
                this.draft.codex.custom_monthly_usd = if t.is_empty() {
                    None
                } else {
                    t.parse::<f64>().ok()
                };
                cx.notify();
            }
        },
    )
    .detach();
    cx.subscribe(&inputs.codex_home, |this, _, ev: &TextInputEvent, cx| {
        if let TextInputEvent::Change(val) = ev {
            let t = val.trim();
            this.draft.codex.codex_home = (!t.is_empty()).then(|| std::path::PathBuf::from(t));
            cx.notify();
        }
    })
    .detach();
    cx.subscribe(&inputs.agy_cli_dir, |this, _, ev: &TextInputEvent, cx| {
        if let TextInputEvent::Change(val) = ev {
            let t = val.trim();
            this.draft.antigravity.cli_dir = (!t.is_empty()).then(|| std::path::PathBuf::from(t));
            cx.notify();
        }
    })
    .detach();
    cx.subscribe(&inputs.agy_app_dir, |this, _, ev: &TextInputEvent, cx| {
        if let TextInputEvent::Change(val) = ev {
            let t = val.trim();
            this.draft.antigravity.app_dir = (!t.is_empty()).then(|| std::path::PathBuf::from(t));
            cx.notify();
        }
    })
    .detach();
    cx.subscribe(
        &inputs.low_quota_threshold,
        |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Change(val) = ev {
                if let Ok(n) = val.trim().parse::<f64>()
                    && n.is_finite()
                {
                    this.draft.alerts.low_quota_threshold_pct = n.clamp(0.0, 100.0);
                }
                cx.notify();
            }
        },
    )
    .detach();
    cx.subscribe(&inputs.web_port, |this, _, ev: &TextInputEvent, cx| {
        if let TextInputEvent::Change(val) = ev {
            if let Ok(n) = val.trim().parse::<u16>()
                && n > 0
            {
                this.draft.web_server.port = n;
            }
            cx.notify();
        }
    })
    .detach();

    for input in [
        &inputs.override_model_id,
        &inputs.override_input_per_m,
        &inputs.override_cache_read_per_m,
        &inputs.override_output_per_m,
    ] {
        cx.subscribe(input, |this, _, ev: &TextInputEvent, cx| {
            if matches!(ev, TextInputEvent::Submit) {
                this.submit_pricing_override(cx);
            }
        })
        .detach();
    }
}
