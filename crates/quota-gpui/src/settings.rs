use quota_core::config::DesktopConfig;
use quota_core::{AppConfig, WatchHub};
use tokio::sync::{mpsc::UnboundedSender, watch};

use crate::backend::AppEvent;

#[derive(Clone)]
struct Preferences {
    desktop: DesktopConfig,
    web_enabled: bool,
    revision: u64,
}

pub struct SettingsWriter {
    changes: watch::Sender<Preferences>,
    revision: u64,
    pub pending: bool,
}

impl SettingsWriter {
    pub fn start(hub: WatchHub, config: &AppConfig, events: UnboundedSender<AppEvent>) -> Self {
        let (changes, mut rx) = watch::channel(Preferences {
            desktop: config.desktop.clone(),
            web_enabled: config.web_server.enabled,
            revision: 0,
        });
        tokio::spawn(async move {
            // Each request carries every editable preference. A slow write can safely
            // skip intermediate revisions, including successive drags or theme clicks.
            while rx.changed().await.is_ok() {
                let preferences = rx.borrow_and_update().clone();
                let revision = preferences.revision;
                let hub = hub.clone();
                let result = tokio::task::spawn_blocking(move || {
                    hub.update_desktop_settings(|desktop, web| {
                        *desktop = preferences.desktop;
                        web.enabled = preferences.web_enabled;
                    })
                })
                .await
                .map_err(anyhow::Error::from)
                .and_then(std::convert::identity);
                let error = result.err().map(|error| format!("保存设置失败，{error:#}"));
                if let Some(error) = &error {
                    crate::log_error(error);
                }
                if events
                    .send(AppEvent::SettingsSaved { revision, error })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            changes,
            revision: 0,
            pending: false,
        }
    }

    pub fn save(&mut self, config: &AppConfig) {
        self.revision = self.revision.wrapping_add(1);
        self.pending = true;
        self.changes.send_replace(Preferences {
            desktop: config.desktop.clone(),
            web_enabled: config.web_server.enabled,
            revision: self.revision,
        });
    }

    pub fn acknowledge(&mut self, revision: u64) -> bool {
        if revision != self.revision {
            return false;
        }
        self.pending = false;
        true
    }
}
