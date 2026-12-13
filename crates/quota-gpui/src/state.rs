use quota_core::model::CurrencyMode;
use quota_core::watcher::PublishedSnapshots;
use quota_core::AppConfig;
use std::sync::Arc;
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
    Quit,
}

#[derive(Debug, Clone, Copy)]
pub enum Preference {
    CycleTheme,
    ToggleShowPill,
    TogglePillMode,
    TogglePillHoverPopover,
}

pub struct QuotaStore {
    pub snapshot: Option<Arc<PublishedSnapshots>>,
    pub config: AppConfig,
    pub currency_override: Option<CurrencyMode>,
    pub web_status: WebServerStatus,
    pub web_pending: usize,
    pub save_error: Option<String>,
    pub refreshing: bool,
    pub last_error: Option<String>,
    pub pill_hovered: bool,
    pub pill_docked: bool,
    pub popover_visible: bool,
    pub popover_focused: bool,
    pub popover_any_expanded: bool,
    #[cfg(test)]
    pub resize_count: usize,
    pub measured_popover_height: Option<f32>,
    pub tx: UnboundedSender<HostCommand>,
}

impl QuotaStore {
    pub fn new(config: AppConfig, tx: UnboundedSender<HostCommand>) -> Self {
        let port = config.web_server.port;
        Self {
            snapshot: None,
            web_pending: usize::from(config.web_server.enabled),
            save_error: None,
            config,
            currency_override: None,
            web_status: WebServerStatus {
                running: false,
                port,
                url: None,
            },
            refreshing: false,
            last_error: None,
            pill_hovered: false,
            pill_docked: false,
            popover_visible: false,
            popover_focused: false,
            popover_any_expanded: false,
            #[cfg(test)]
            resize_count: 0,
            measured_popover_height: None,
            tx,
        }
    }

    pub fn send(&self, cmd: HostCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn active_currency(&self) -> CurrencyMode {
        self.currency_override
            .or_else(|| {
                self.snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.dashboard.currency)
            })
            .unwrap_or(self.config.currency)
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
