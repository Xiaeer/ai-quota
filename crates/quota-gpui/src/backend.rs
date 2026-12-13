use std::sync::Arc;
use std::time::Duration;

use quota_core::config::WebServerConfig;
use quota_core::watcher::PublishedSnapshots;
use quota_core::{AppConfig, WatchHub};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::spawn_blocking;
use tokio::time::MissedTickBehavior;

use crate::settings::SettingsWriter;
use crate::web_server::{WebServerManager, WebServerStatus};
use crate::{log_error, win32};

pub enum AppEvent {
    Snapshot(Arc<PublishedSnapshots>),
    SettingsSaved {
        revision: u64,
        error: Option<String>,
    },
    WebStatus {
        status: WebServerStatus,
        request: WebRequest,
        error: Option<String>,
    },
    RefreshDone(Option<String>),
    Error(String),
    HoverOpenFired(u64),
    HoverCloseFired(u64),
    CountdownTick,
    FullscreenChanged(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebRequest {
    Start,
    Toggle,
    OpenBrowser,
}

pub struct Backend {
    pub events: UnboundedReceiver<AppEvent>,
    pub event_tx: UnboundedSender<AppEvent>,
    pub web: UnboundedSender<WebRequest>,
    pub refresh: UnboundedSender<()>,
    pub settings: SettingsWriter,
}

impl Backend {
    pub fn start(hub: WatchHub, config: &AppConfig) -> Self {
        let (event_tx, events) = mpsc::unbounded_channel();
        let (web, web_rx) = mpsc::unbounded_channel();
        let (refresh, refresh_rx) = mpsc::unbounded_channel();
        let settings = SettingsWriter::start(hub.clone(), config, event_tx.clone());
        if config.web_server.enabled {
            web.send(WebRequest::Start)
                .expect("WebUI receiver just created");
        }
        start_snapshots(hub.clone(), event_tx.clone());
        start_alerts(hub.clone());
        tokio::spawn(refresh_worker(hub.clone(), refresh_rx, event_tx.clone()));
        tokio::spawn(web_worker(
            hub,
            config.web_server.port,
            web_rx,
            event_tx.clone(),
        ));
        tokio::spawn(countdown(event_tx.clone()));
        tokio::spawn(watch_fullscreen(event_tx.clone()));
        Self {
            events,
            event_tx,
            web,
            refresh,
            settings,
        }
    }
}

pub fn start_snapshots(hub: WatchHub, events: UnboundedSender<AppEvent>) {
    let mut published = hub.subscribe_published();
    let updates = events.clone();
    tokio::spawn(async move {
        loop {
            let snapshot = published.borrow_and_update().clone();
            if let Some(snapshot) = snapshot
                && updates.send(AppEvent::Snapshot(snapshot)).is_err()
            {
                break;
            }
            if published.changed().await.is_err() {
                break;
            }
        }
    });
    // The initial incremental scan publishes through the same watch channel.
    tokio::spawn(async move {
        let result = spawn_blocking(move || hub.ensure_published()).await;
        if let Err(error) = result
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity)
        {
            report_error(&events, format!("读取初始快照失败，{error:#}"));
        }
    });
}

fn start_alerts(hub: WatchHub) {
    let Some(mut alerts) = hub.take_alerts() else {
        return;
    };
    tokio::spawn(async move {
        while let Some(alert) = alerts.recv().await {
            let hub = hub.clone();
            let result = spawn_blocking(move || {
                let delivery = win32::send_alert_toast(&alert);
                if let Err(error) = hub.finish_alert(&alert, delivery.is_ok()) {
                    log_error(&format!("更新通知记录失败: {error:#}"));
                }
                if let Err(error) = delivery {
                    log_error(&format!("{error:#}"));
                }
            })
            .await;
            if let Err(error) = result {
                log_error(&format!("通知任务异常: {error}"));
            }
        }
    });
}

async fn refresh_worker(
    hub: WatchHub,
    mut requests: UnboundedReceiver<()>,
    events: UnboundedSender<AppEvent>,
) {
    while requests.recv().await.is_some() {
        let hub = hub.clone();
        let result = spawn_blocking(move || hub.force_refresh().map(|_| ())).await;
        let error = result
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity)
            .err()
            .map(|error| format!("刷新失败，{error:#}"));
        if let Some(error) = &error {
            log_error(error);
        }
        let _ = events.send(AppEvent::RefreshDone(error));
    }
}

async fn countdown(events: UnboundedSender<AppEvent>) {
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticks.tick().await;
    loop {
        ticks.tick().await;
        if events.send(AppEvent::CountdownTick).is_err() {
            break;
        }
    }
}

async fn watch_fullscreen(events: UnboundedSender<AppEvent>) {
    let mut ticks = tokio::time::interval(Duration::from_secs(2));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_active = false;
    loop {
        ticks.tick().await;
        let active = spawn_blocking(win32::is_fullscreen_app_active)
            .await
            .unwrap_or(false);
        if active != last_active {
            last_active = active;
            if events.send(AppEvent::FullscreenChanged(active)).is_err() {
                break;
            }
        }
    }
}

fn report_error(events: &UnboundedSender<AppEvent>, error: String) {
    log_error(&error);
    let _ = events.send(AppEvent::Error(error));
}

async fn web_worker(
    hub: WatchHub,
    port: u16,
    mut requests: UnboundedReceiver<WebRequest>,
    events: UnboundedSender<AppEvent>,
) {
    let mut manager = WebServerManager::default();
    while let Some(request) = requests.recv().await {
        let status = manager.status(port);
        match request {
            WebRequest::Start | WebRequest::Toggle => {
                // Resolve queued toggles serially against the actual listener.
                let desired = WebServerConfig {
                    enabled: request == WebRequest::Start || !status.running,
                    port,
                };
                apply_web(&mut manager, &hub, desired, request, &events).await;
            }
            WebRequest::OpenBrowser => {
                let Some(url) = status.url else {
                    let _ = events.send(AppEvent::WebStatus {
                        status,
                        request,
                        error: Some("WebUI 已停止，请重新启用".to_owned()),
                    });
                    continue;
                };
                let events = events.clone();
                tokio::spawn(async move {
                    let result = spawn_blocking(move || open::that(url)).await;
                    let error = match result {
                        Ok(Ok(())) => return,
                        Ok(Err(error)) => error.to_string(),
                        Err(error) => error.to_string(),
                    };
                    report_error(&events, format!("打开浏览器失败，{error}"));
                });
            }
        }
    }
    manager.stop().await;
}

async fn apply_web(
    manager: &mut WebServerManager,
    hub: &WatchHub,
    desired: WebServerConfig,
    request: WebRequest,
    events: &UnboundedSender<AppEvent>,
) {
    let error = match manager.prepare(&desired).await {
        Ok(prepared) => {
            manager.apply(hub, desired.enabled, prepared).await;
            None
        }
        Err(error) => {
            let message = format!("切换 WebUI 失败，{error:#}");
            log_error(&message);
            Some(message)
        }
    };
    let _ = events.send(AppEvent::WebStatus {
        status: manager.status(desired.port),
        request,
        error,
    });
}
