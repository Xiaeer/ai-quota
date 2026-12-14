use std::sync::Arc;

use quota_core::model::{
    CurrencyMode, EffectivePricingRow, PricingDiffReport, SessionRequestsPage, SessionRequestsQuery,
};
use quota_core::pricing::PriceOverrideEdit;
use quota_core::watcher::PublishedSnapshots;
use quota_core::AppConfig;
use tokio::sync::mpsc::UnboundedSender;

use crate::format::{effective_freshness, forecast_label};
use crate::web_server::WebServerStatus;
use crate::win32::{ScreenRect, POPOVER_MAX_HEIGHT, POPOVER_MIN_HEIGHT};

#[derive(Debug, Clone)]
pub enum HostCommand {
    TogglePopover {
        anchor: Option<ScreenRect>,
        toggle: bool,
        activate: bool,
    },
    FocusPopover,
    HidePopover,
    ResizePopover(f32),
    OpenMainPanel,
    HideMainPanel,
    #[cfg(test)]
    ExpireHiddenWindows,
    SetPillHovered(bool),
    SetPopoverHovered(bool),
    StartPillDrag {
        hwnd: isize,
    },
    ShowPillMenu {
        hwnd: isize,
    },
    ForceRefresh,
    ChangePreference(Preference),
    ToggleWebServer,
    OpenWebUi,
    OpenExternalUrl(String),
    SaveFullConfig {
        base: Box<AppConfig>,
        edited: Box<AppConfig>,
    },
    SavePricingOverride {
        model_id: String,
        override_price: PriceOverrideEdit,
    },
    DeletePricingOverride {
        model_id: String,
    },
    LoadEffectivePricing,
    LoadSessionRequests {
        request_id: u64,
        query: SessionRequestsQuery,
    },
    PreviewOfficialPricing,
    ApplyOfficialPricing {
        proposed_toml: String,
        file_version: String,
    },
    SetupAgyStatusline {
        uninstall: bool,
    },
    Quit,
}

#[derive(Debug, Clone, Copy)]
pub enum Preference {
    CycleTheme,
    ToggleShowPill,
    TogglePillMode,
    TogglePillHoverPopover,
    ToggleAutostart,
}

#[derive(Debug, Clone)]
pub struct PanelNotice {
    pub text: String,
    pub is_error: bool,
}

pub struct QuotaStore {
    pub snapshot: Option<Arc<PublishedSnapshots>>,
    pub config: AppConfig,
    pub config_revision: u64,
    pub last_full_config_save_id: u64,
    pub currency_override: Option<CurrencyMode>,
    pub web_status: WebServerStatus,
    pub web_pending: usize,
    pub autostart_enabled: bool,
    pub save_error: Option<String>,
    pub refreshing: bool,
    pub last_error: Option<String>,
    pub pill_hovered: bool,
    pub pill_docked: bool,
    pub popover_visible: bool,
    pub popover_focused: bool,
    pub popover_any_expanded: bool,
    pub main_panel_visible: bool,
    pub config_writes: usize,
    pub write_error: Option<String>,
    pub web_error: Option<String>,
    pub statusline_busy: bool,
    pub effective_pricing: Arc<[EffectivePricingRow]>,
    pub pricing_revision: Option<u64>,
    pub pricing_loading: bool,
    pub pricing_error: Option<String>,
    pub pricing_preview_loading: bool,
    pub pricing_preview: Option<Arc<PricingDiffReport>>,
    pub pricing_preview_error: Option<String>,
    pub pricing_applying: bool,
    pub panel_notice: Option<PanelNotice>,
    pub session_page: Option<Result<Arc<SessionRequestsPage>, String>>,
    session_request_id: u64,
    #[cfg(test)]
    pub resize_count: usize,
    pub measured_popover_height: Option<f32>,
    pub tx: UnboundedSender<HostCommand>,
}

impl QuotaStore {
    pub fn new(config: AppConfig, tx: UnboundedSender<HostCommand>) -> Self {
        let port = config.web_server.port;
        let autostart = crate::win32::is_autostart_enabled().unwrap_or(config.desktop.autostart);
        Self {
            snapshot: None,
            web_pending: usize::from(crate::WITH_PANELS && config.web_server.enabled),
            save_error: None,
            config,
            config_revision: 1,
            last_full_config_save_id: 0,
            currency_override: None,
            web_status: WebServerStatus {
                running: false,
                port,
                url: None,
            },
            autostart_enabled: autostart,
            refreshing: false,
            last_error: None,
            pill_hovered: false,
            pill_docked: false,
            popover_visible: false,
            popover_focused: false,
            popover_any_expanded: false,
            main_panel_visible: false,
            config_writes: 0,
            write_error: None,
            web_error: None,
            statusline_busy: false,
            effective_pricing: Arc::default(),
            pricing_revision: None,
            pricing_loading: false,
            pricing_error: None,
            pricing_preview_loading: false,
            pricing_preview: None,
            pricing_preview_error: None,
            pricing_applying: false,
            panel_notice: None,
            session_page: None,
            session_request_id: 0,
            #[cfg(test)]
            resize_count: 0,
            measured_popover_height: None,
            tx,
        }
    }

    pub fn send(&self, cmd: HostCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn writes_pending(&self) -> bool {
        self.config_writes > 0
            || self.web_pending > 0
            || self.pricing_applying
            || self.statusline_busy
    }

    pub fn write_failed(&mut self, error: String) {
        self.write_error = Some(error.clone());
        self.set_notice(error, true);
    }

    pub fn alloc_request_id(&mut self) -> u64 {
        self.session_page = None;
        self.session_request_id = self.session_request_id.wrapping_add(1).max(1);
        self.session_request_id
    }

    pub fn accept_session_page(
        &mut self,
        id: u64,
        page: Result<SessionRequestsPage, String>,
    ) -> bool {
        if id != self.session_request_id {
            return false;
        }
        self.session_page = Some(page.map(Arc::new));
        true
    }

    pub fn set_notice(&mut self, text: impl Into<String>, is_error: bool) {
        self.panel_notice = Some(PanelNotice {
            text: text.into(),
            is_error,
        });
    }

    pub fn clear_notice(&mut self) {
        self.panel_notice = None;
        self.write_error = None;
    }

    pub fn active_currency(&self) -> CurrencyMode {
        self.currency_override.unwrap_or(self.config.currency)
    }

    /// Returns the measured popover logical height once painted, falling back to a tight content
    /// estimate before the first frame so collapsed provider cards fit without scrolling while
    /// expanding details grows up to `POPOVER_MAX_HEIGHT` and scrolls smoothly.
    pub fn desired_popover_height(&self) -> f32 {
        if let Some(measured) = self.measured_popover_height {
            return measured.clamp(POPOVER_MIN_HEIGHT, POPOVER_MAX_HEIGHT);
        }
        if self.popover_any_expanded {
            return POPOVER_MAX_HEIGHT;
        }
        let Some(snapshot) = &self.snapshot else {
            return POPOVER_MIN_HEIGHT;
        };
        let enabled = snapshot.dashboard.providers.iter().filter(|p| p.enabled);
        let now_ms = chrono::Utc::now().timestamp_millis();
        // Matches measured layout on Windows DirectWrite: header(~89) + footer(~28) + borders/padding(~16).
        let mut h = 89.0_f32 + 28.0 + 16.0;
        for (idx, p) in enabled.enumerate() {
            if idx > 0 {
                h += 6.0;
            }
            let has_forecast = [p.five_hour_quota.as_ref(), p.weekly_quota.as_ref()]
                .into_iter()
                .flatten()
                .any(|card| {
                    if card.disabled {
                        return false;
                    }
                    let eff = effective_freshness(card, now_ms);
                    !matches!(
                        eff,
                        quota_core::model::FreshnessState::Expired
                            | quota_core::model::FreshnessState::Stale
                    ) && forecast_label(card).is_some()
                });
            h += if has_forecast { 268.0 } else { 246.0 };
        }
        h.clamp(POPOVER_MIN_HEIGHT, POPOVER_MAX_HEIGHT)
    }
}
