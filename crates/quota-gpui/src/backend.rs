use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "panels")]
use anyhow::{anyhow, Context};
#[cfg(feature = "panels")]
use global_hotkey::hotkey::HotKey;
use quota_core::config::PricingConfig;
#[cfg(feature = "panels")]
use quota_core::config::{merge_config_edit, validate_config, WebServerConfig};
use quota_core::model::{
    EffectivePricingRow, PricingDiffReport, SessionRequestsPage, SessionRequestsQuery,
};
use quota_core::pricing::PriceOverrideEdit;
#[cfg(feature = "panels")]
use quota_core::providers::antigravity::{
    configure_agy_statusline, default_agy_settings_path, statusline_command,
};
use quota_core::watcher::PublishedSnapshots;
use quota_core::{AppConfig, WatchHub};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
#[cfg(feature = "panels")]
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::spawn_blocking;
use tokio::time::MissedTickBehavior;

#[cfg(feature = "panels")]
use crate::format::validate_external_url;
use crate::performance::Recorder;
use crate::settings::SettingsWriter;
#[cfg(feature = "panels")]
use crate::web_server::WebServerManager;
use crate::{log_error, platform};
use quota_core::model::WebServerStatus;

#[cfg_attr(not(feature = "panels"), allow(dead_code))]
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
    FullConfigSaved {
        result: Result<(Box<AppConfig>, WebServerStatus, Option<String>), String>,
    },
    PricingMutationDone {
        result: Result<(PricingConfig, String, Option<String>), String>,
    },
    EffectivePricingLoaded {
        rows: Result<(u64, Vec<EffectivePricingRow>), String>,
    },
    SessionRequestsLoaded {
        request_id: u64,
        page: Result<SessionRequestsPage, String>,
    },
    OfficialPricingPreviewed {
        report: Result<PricingDiffReport, String>,
    },
    OfficialPricingApplied {
        error: Option<String>,
    },
    StatuslineSetupDone {
        result: Result<String, String>,
    },
    RefreshDone(Option<String>),
    Error(String),
    HoverOpenFired(u64),
    HoverCloseFired(u64),
    CountdownTick,
    FullscreenChanged(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "panels"), allow(dead_code))]
pub enum WebRequest {
    Start,
    Toggle,
    OpenBrowser,
}

#[derive(Debug)]
#[cfg_attr(not(feature = "panels"), allow(dead_code))]
pub enum PanelRpc {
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
    OpenExternalUrl(String),
}

// Keep the last committed port with the listener. Opening the browser must not wait for a scan.
#[cfg(feature = "panels")]
struct WebState {
    manager: WebServerManager,
    port: u16,
}

pub struct Backend {
    pub events: UnboundedReceiver<AppEvent>,
    pub event_tx: UnboundedSender<AppEvent>,
    pub web: UnboundedSender<WebRequest>,
    pub refresh: UnboundedSender<()>,
    pub rpc: UnboundedSender<PanelRpc>,
    pub settings: SettingsWriter,
    pub performance: Recorder,
}

impl Backend {
    pub fn start(hub: WatchHub, config: &AppConfig) -> Self {
        let (event_tx, events) = mpsc::unbounded_channel();
        let performance = Recorder::start(config.desktop.performance_logging, event_tx.clone());
        let (web, web_rx) = mpsc::unbounded_channel();
        let (refresh, refresh_rx) = mpsc::unbounded_channel();
        let (rpc, rpc_rx) = mpsc::unbounded_channel();
        let settings = SettingsWriter::start(hub.clone(), config, event_tx.clone());
        start_snapshots(hub.clone(), event_tx.clone());
        start_alerts(hub.clone());
        tokio::spawn(refresh_worker(hub.clone(), refresh_rx, event_tx.clone()));
        #[cfg(not(feature = "panels"))]
        drop((web_rx, rpc_rx));
        #[cfg(feature = "panels")]
        {
            let web_manager = Arc::new(AsyncMutex::new(WebState {
                manager: WebServerManager::default(),
                port: config.web_server.port,
            }));
            if config.web_server.enabled {
                web.send(WebRequest::Start)
                    .expect("WebUI receiver just created");
            }
            tokio::spawn(web_worker(
                hub.clone(),
                Arc::clone(&web_manager),
                web_rx,
                event_tx.clone(),
            ));
            tokio::spawn(rpc_worker(hub, web_manager, rpc_rx, event_tx.clone()));
        }
        tokio::spawn(countdown(event_tx.clone()));
        Self {
            events,
            event_tx,
            web,
            refresh,
            rpc,
            settings,
            performance,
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
                let delivery = platform::send_alert_toast(&alert.title, &alert.body);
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
        let result = spawn_blocking(move || hub.refresh_published()).await;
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

pub(crate) fn report_error(events: &UnboundedSender<AppEvent>, error: String) {
    log_error(&error);
    let _ = events.send(AppEvent::Error(error));
}

#[cfg(feature = "panels")]
async fn web_worker(
    hub: WatchHub,
    web_manager: Arc<AsyncMutex<WebState>>,
    mut requests: UnboundedReceiver<WebRequest>,
    events: UnboundedSender<AppEvent>,
) {
    while let Some(request) = requests.recv().await {
        let mut web = web_manager.lock().await;
        let configured_port = web.port;
        let status = web.manager.status(configured_port);
        match request {
            WebRequest::Start | WebRequest::Toggle => {
                let desired = WebServerConfig {
                    enabled: request == WebRequest::Start || !status.running,
                    port: configured_port,
                };
                apply_web(&mut web.manager, &hub, desired, request, &events).await;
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
                drop(web);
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
    web_manager.lock().await.manager.stop().await;
}

#[cfg(feature = "panels")]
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

#[cfg(feature = "panels")]
async fn rpc_worker(
    hub: WatchHub,
    web_manager: Arc<AsyncMutex<WebState>>,
    mut requests: UnboundedReceiver<PanelRpc>,
    events: UnboundedSender<AppEvent>,
) {
    while let Some(rpc) = requests.recv().await {
        match rpc {
            // Await mutations in receive order. Reads and network previews run independently.
            PanelRpc::SaveFullConfig { base, edited } => {
                let result = save_full_config_inner(&hub, &web_manager, *base, *edited)
                    .await
                    .map_err(|err| format!("保存设置失败，{err:#}"));
                let _ = events.send(AppEvent::FullConfigSaved { result });
            }
            PanelRpc::SavePricingOverride {
                model_id,
                override_price,
            } => {
                let result = mutate_pricing_override(&hub, model_id, Some(override_price)).await;
                let _ = events.send(AppEvent::PricingMutationDone { result });
            }
            PanelRpc::DeletePricingOverride { model_id } => {
                let result = mutate_pricing_override(&hub, model_id, None).await;
                let _ = events.send(AppEvent::PricingMutationDone { result });
            }
            PanelRpc::LoadEffectivePricing => {
                let hub = hub.clone();
                let events = events.clone();
                tokio::spawn(async move {
                    let rows = spawn_blocking(move || hub.versioned_pricing())
                        .await
                        .map_err(|err| err.to_string())
                        .and_then(|res| res.map_err(|err| format!("{err:#}")));
                    let _ = events.send(AppEvent::EffectivePricingLoaded { rows });
                });
            }
            PanelRpc::LoadSessionRequests { request_id, query } => {
                let hub = hub.clone();
                let events = events.clone();
                tokio::spawn(async move {
                    let page = spawn_blocking(move || hub.session_requests(&query))
                        .await
                        .map_err(|err| err.to_string())
                        .and_then(|res| res.map_err(|err| format!("{err:#}")));
                    let _ = events.send(AppEvent::SessionRequestsLoaded { request_id, page });
                });
            }
            PanelRpc::PreviewOfficialPricing => {
                let hub = hub.clone();
                let events = events.clone();
                tokio::spawn(async move {
                    let report = spawn_blocking(move || hub.preview_pricing_update())
                        .await
                        .map_err(|err| err.to_string())
                        .and_then(|res| res.map_err(|err| format!("{err:#}")));
                    let _ = events.send(AppEvent::OfficialPricingPreviewed { report });
                });
            }
            PanelRpc::ApplyOfficialPricing {
                proposed_toml,
                file_version,
            } => {
                let hub = hub.clone();
                let error =
                    spawn_blocking(move || hub.apply_pricing_update(&proposed_toml, &file_version))
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(std::convert::identity)
                        .err()
                        .map(|err| format!("{err:#}"));
                let _ = events.send(AppEvent::OfficialPricingApplied { error });
            }
            PanelRpc::SetupAgyStatusline { uninstall } => {
                let hub = hub.clone();
                let events = events.clone();
                tokio::spawn(async move {
                    let res = spawn_blocking(move || {
                        let settings_path = default_agy_settings_path();
                        let command = if uninstall {
                            None
                        } else {
                            let live = hub.config()?.antigravity.resolved_live_file();
                            Some(statusline_command(&resolve_sibling_cli()?, &live)?)
                        };
                        let message = configure_agy_statusline(
                            &settings_path,
                            command.as_deref(),
                            true,
                            uninstall,
                        )?;
                        hub.trigger_rebuild();
                        Ok::<_, anyhow::Error>(message)
                    })
                    .await
                    .map_err(|err| err.to_string())
                    .and_then(|r| r.map_err(|err| format!("{err:#}")));
                    let _ = events.send(AppEvent::StatuslineSetupDone { result: res });
                });
            }
            PanelRpc::OpenExternalUrl(url) => {
                let events = events.clone();
                tokio::spawn(async move {
                    match validate_external_url(&url) {
                        Ok(safe) => {
                            let res = spawn_blocking(move || open::that(safe)).await;
                            if let Ok(Err(err)) = res {
                                report_error(&events, format!("打开链接失败，{err}"));
                            } else if let Err(err) = res {
                                report_error(&events, format!("打开链接失败，{err}"));
                            }
                        }
                        Err(err) => {
                            report_error(&events, format!("{err:#}"));
                        }
                    }
                });
            }
        }
    }
}

#[cfg(feature = "panels")]
async fn save_full_config_inner(
    hub: &WatchHub,
    web_manager: &Arc<AsyncMutex<WebState>>,
    base: AppConfig,
    edited: AppConfig,
) -> anyhow::Result<(Box<AppConfig>, WebServerStatus, Option<String>)> {
    let hub_read = hub.clone();
    let previous = spawn_blocking(move || hub_read.config())
        .await
        .map_err(anyhow::Error::from)??;
    let mut merged = previous.clone();
    merge_config_edit(&mut merged, &base, &edited)?;
    validate_config(&merged)?;

    let raw_hotkey = merged.desktop.global_hotkey.trim();
    if !raw_hotkey.is_empty() && raw_hotkey.parse::<HotKey>().is_err() {
        return Err(anyhow!("全局热键格式无效: {raw_hotkey}"));
    }

    for (model, rates) in &merged.pricing.overrides {
        if previous.pricing.overrides.get(model) != Some(rates)
            && !quota_core::pricing::is_valid_override(rates)
        {
            return Err(anyhow!(
                "模型 {model} 的单价必须是有限的非负数且小于 $1000/1M"
            ));
        }
    }

    let prepared = web_manager
        .lock()
        .await
        .manager
        .prepare(&merged.web_server)
        .await?;

    let hub_save = hub.clone();
    let mut comparable = previous;
    comparable.desktop = merged.desktop.clone();
    comparable.web_server = merged.web_server.clone();
    let needs_refresh = merged != comparable;
    let saved = spawn_blocking(move || {
        hub_save.reload_config(merged)?;
        hub_save.config()
    })
    .await??;

    let mut web = web_manager.lock().await;
    web.manager
        .apply(hub, saved.web_server.enabled, prepared)
        .await;
    web.port = saved.web_server.port;
    let web_status = web.manager.status(web.port);
    drop(web);
    let warning = if needs_refresh {
        refresh_after_save(hub).await
    } else {
        None
    };
    Ok((Box::new(saved), web_status, warning))
}

// Commit and refresh are separate outcomes. Never discard a committed change on scan failure.
#[cfg(feature = "panels")]
async fn refresh_after_save(hub: &WatchHub) -> Option<String> {
    let hub = hub.clone();
    spawn_blocking(move || hub.refresh_after_config_change())
        .await
        .map_err(anyhow::Error::from)
        .and_then(std::convert::identity)
        .err()
        .map(|err| format!("数据刷新失败，{err:#}。请重试刷新"))
}

#[cfg(feature = "panels")]
async fn mutate_pricing_override(
    hub: &WatchHub,
    model_id: String,
    edit: Option<PriceOverrideEdit>,
) -> Result<(PricingConfig, String, Option<String>), String> {
    let writer = hub.clone();
    let notice = if edit.is_some() {
        format!("已保存模型 {model_id} 的自定义单价")
    } else {
        format!("已删除模型 {model_id} 的自定义单价")
    };
    let pricing = spawn_blocking(move || writer.edit_pricing_override(&model_id, edit))
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| format!("更新单价失败，{err:#}"))?;
    Ok((pricing, notice, refresh_after_save(hub).await))
}

#[cfg(feature = "panels")]
fn resolve_sibling_cli() -> anyhow::Result<std::path::PathBuf> {
    let filename = if cfg!(windows) {
        "ai-quota-cli.exe"
    } else {
        "ai-quota-cli"
    };
    let exe = std::env::current_exe().context("无法读取桌面程序路径")?;
    let path = exe
        .parent()
        .map(|dir| dir.join(filename))
        .filter(|path| path.is_file())
        .or_else(|| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(filename))
                .find(|path| path.is_file())
        })
        .ok_or_else(|| anyhow!("找不到 {filename}，请重新安装带命令行组件的 AI Quota"))?;
    Ok(path)
}
