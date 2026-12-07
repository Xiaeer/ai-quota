use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use quota_core::{AppConfig, DashboardViewModel, WatchHub};
use serde_json::Value;
use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};
use tauri_plugin_opener::OpenerExt as _;
use tokio::sync::{broadcast, Mutex as AsyncMutex};

use crate::notify::send_toast;
use crate::vibrancy::ScreenRect;
use crate::web_server::{WebServerManager, WebServerStatus};
use crate::windows::{self, PopoverAnchor, WindowLayout};

pub const TRAY_ID: &str = "main-tray";

pub struct AppState {
    pub hub: WatchHub,
    pub web_server: AsyncMutex<WebServerManager>,
    pub windows: Mutex<WindowLayout>,
    pub pill_dragging: AtomicBool,
    active_shortcut: Mutex<Option<Shortcut>>,
    config_update: AsyncMutex<()>,
}

impl AppState {
    pub fn new(hub: WatchHub) -> Self {
        Self {
            hub,
            web_server: AsyncMutex::new(WebServerManager::default()),
            windows: Mutex::new(WindowLayout::default()),
            pill_dragging: AtomicBool::new(false),
            active_shortcut: Mutex::new(None),
            config_update: AsyncMutex::new(()),
        }
    }
}

pub struct TrayControls {
    pub menu: Menu<Wry>,
    popover: MenuItem<Wry>,
    pill: CheckMenuItem<Wry>,
    pill_tps: CheckMenuItem<Wry>,
    autostart: CheckMenuItem<Wry>,
    web: CheckMenuItem<Wry>,
    open_web: MenuItem<Wry>,
}

pub fn setup_tray(app: &AppHandle, config: &AppConfig) -> Result<()> {
    let popover = MenuItem::with_id(app, "popover", "打开快查弹窗", true, None::<&str>)?;
    let dashboard = MenuItem::with_id(app, "dashboard", "展开完整复盘大盘", true, None::<&str>)?;
    let pill = CheckMenuItem::with_id(
        app,
        "pill",
        "显示悬浮胶囊",
        true,
        config.desktop.show_pill,
        None::<&str>,
    )?;
    let pill_tps = CheckMenuItem::with_id(
        app,
        "pill-tps",
        "胶囊显示额度 + TPS / 倒计时",
        true,
        config.desktop.pill_mode == "quota-tps",
        None::<&str>,
    )?;
    let autostart =
        CheckMenuItem::with_id(app, "autostart", "开机自启", true, false, None::<&str>)?;
    let web = CheckMenuItem::with_id(app, "web", "启用本地只读 WebUI", true, false, None::<&str>)?;
    let open_web = MenuItem::with_id(
        app,
        "open-web",
        "在浏览器打开本地只读 WebUI",
        false,
        None::<&str>,
    )?;
    let refresh = MenuItem::with_id(app, "refresh", "立即刷新本地日志", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "退出 AI Quota", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &popover, &dashboard, &pill, &pill_tps, &refresh, &web, &open_web, &autostart,
            &separator, &quit,
        ],
    )?;
    let icon = app.default_window_icon().cloned().context("缺少托盘图标")?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("AI Quota · 正在读取本地日志…")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                windows::run(tray.app_handle(), move |app| {
                    windows::show_popover(
                        app,
                        PopoverAnchor::Tray(Some(ScreenRect::from_tray(rect))),
                        true,
                        true,
                    )
                });
            }
        })
        .build(app)?;
    app.manage(TrayControls {
        menu,
        popover,
        pill,
        pill_tps,
        autostart,
        web,
        open_web,
    });
    Ok(())
}

pub fn on_menu(app: &AppHandle, event: MenuEvent) {
    let id = event.id().as_ref();
    match id {
        "popover" => windows::run(app, |app| {
            windows::show_popover(app, PopoverAnchor::Tray(None), false, false)
        }),
        "dashboard" => windows::run(app, windows::open_dashboard),
        "refresh" => app.state::<AppState>().hub.trigger_force_refresh(),
        "quit" => app.exit(0),
        "open-web" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                match web_status(&app).await {
                    Ok(status) => {
                        if let Some(url) = status.url {
                            report(app.opener().open_url(url, None::<&str>).map_err(Into::into));
                        }
                    }
                    Err(err) => report(Err(err)),
                }
            });
        }
        "pill" | "pill-tps" | "autostart" | "web" => {
            let app = app.clone();
            let id = id.to_owned();
            tauri::async_runtime::spawn(async move {
                let result = update_config(&app, |config| {
                    match id.as_str() {
                        "pill" => config.desktop.show_pill = !config.desktop.show_pill,
                        "pill-tps" => {
                            config.desktop.pill_mode = if config.desktop.pill_mode == "quota-tps" {
                                "quota".to_owned()
                            } else {
                                "quota-tps".to_owned()
                            };
                        }
                        "autostart" => config.desktop.autostart = !config.desktop.autostart,
                        "web" => config.web_server.enabled = !config.web_server.enabled,
                        _ => {}
                    }
                    Ok(())
                })
                .await;
                if let Err(err) = result {
                    report(Err(err));
                    if let Ok(config) = app.state::<AppState>().hub.config() {
                        report(sync_tray(&app, &config).await);
                    }
                }
            });
        }
        _ => {}
    }
}

fn report(result: Result<()>) {
    if let Err(err) = result {
        eprintln!("桌面宿主: {err:#}");
    }
}

fn replace_shortcut(app: &AppHandle, value: &str) -> Result<()> {
    let state = app.state::<AppState>();
    let desired = match value.trim() {
        "" => None,
        raw => Some(
            raw.parse::<Shortcut>()
                .map_err(|_| anyhow!("全局热键格式无效: {raw}"))?,
        ),
    };
    let mut active = state
        .active_shortcut
        .lock()
        .map_err(|_| anyhow!("无法更新全局热键"))?;
    if *active == desired {
        return Ok(());
    }
    let manager = app.global_shortcut();
    if let Some(next) = desired {
        manager
            .register(next)
            .context("全局热键注册失败，可能已被占用")?;
    }
    if let Some(previous) = *active {
        if let Err(err) = manager.unregister(previous) {
            if let Some(next) = desired {
                let _ = manager.unregister(next);
            }
            return Err(err).context("无法注销原有全局热键");
        }
    }
    *active = desired;
    Ok(())
}

fn sync_autostart(app: &AppHandle, enabled: bool) -> Result<()> {
    let manager = app.autolaunch();
    if manager.is_enabled()? != enabled {
        if enabled {
            manager.enable()?;
        } else {
            manager.disable()?;
        }
    }
    Ok(())
}

async fn sync_web(app: &AppHandle, config: &AppConfig) -> Result<()> {
    let state = app.state::<AppState>();
    let mut server = state.web_server.lock().await;
    let prepared = server.prepare(&config.web_server).await?;
    server
        .apply(&state.hub, config.web_server.enabled, prepared)
        .await;
    Ok(())
}

pub async fn web_status(app: &AppHandle) -> Result<WebServerStatus> {
    let state = app.state::<AppState>();
    let server = state.web_server.lock().await;
    let hub = state.hub.clone();
    let config = tauri::async_runtime::spawn_blocking(move || hub.config()).await??;
    Ok(server.status(config.web_server.port))
}

async fn sync_tray(app: &AppHandle, config: &AppConfig) -> Result<()> {
    let tray = app.state::<TrayControls>();
    let state = app.state::<AppState>();
    let hotkey = *state
        .active_shortcut
        .lock()
        .map_err(|_| anyhow!("无法读取全局热键"))?;
    let label = match hotkey {
        Some(shortcut) => format!("打开快查弹窗 ({shortcut})"),
        None => "打开快查弹窗".to_owned(),
    };
    tray.popover.set_text(label)?;
    tray.pill.set_checked(config.desktop.show_pill)?;
    tray.pill_tps
        .set_checked(config.desktop.pill_mode == "quota-tps")?;
    let enabled = app.autolaunch().is_enabled();
    tray.autostart.set_enabled(enabled.is_ok())?;
    tray.autostart.set_checked(enabled.unwrap_or(false))?;
    let running = state
        .web_server
        .lock()
        .await
        .status(config.web_server.port)
        .running;
    tray.web.set_checked(running)?;
    tray.open_web.set_enabled(running)?;
    Ok(())
}

pub async fn update_config(
    app: &AppHandle,
    edit: impl FnOnce(&mut AppConfig) -> Result<()> + Send,
) -> Result<DashboardViewModel> {
    edit_config(app, |config, _| edit(config)).await
}

pub async fn edit_config(
    app: &AppHandle,
    edit: impl FnOnce(&mut AppConfig, &quota_core::pricing::PricingCatalog) -> Result<()> + Send,
) -> Result<DashboardViewModel> {
    let state = app.state::<AppState>();
    let _lock = state.config_update.lock().await;
    let hub = state.hub.clone();
    let (previous, pricing) =
        tauri::async_runtime::spawn_blocking(move || hub.config_and_pricing()).await??;
    let mut config = previous.clone();
    edit(&mut config, &pricing)?;
    validate_config(&config)?;
    for (model, rates) in &config.pricing.overrides {
        if previous.pricing.overrides.get(model) != Some(rates)
            && !quota_core::pricing::is_valid_override(rates)
        {
            return Err(anyhow!(
                "模型 {model} 的单价必须是有限的非负数且小于 $1000/1M"
            ));
        }
    }
    let mut server = state.web_server.lock().await;
    let prepared = server.prepare(&config.web_server).await?;
    replace_shortcut(app, &config.desktop.global_hotkey)?;
    if config.desktop.autostart != previous.desktop.autostart {
        if let Err(err) = sync_autostart(app, config.desktop.autostart) {
            report(replace_shortcut(app, &previous.desktop.global_hotkey));
            return Err(err).context("同步开机自启失败");
        }
    }
    let hub = state.hub.clone();
    let saved = config.clone();
    let persisted = tauri::async_runtime::spawn_blocking(move || hub.reload_config(saved))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result);
    if let Err(err) = persisted {
        if config.desktop.autostart != previous.desktop.autostart {
            report(sync_autostart(app, previous.desktop.autostart));
        }
        report(replace_shortcut(app, &previous.desktop.global_hotkey));
        return Err(err);
    }

    server
        .apply(&state.hub, config.web_server.enabled, prepared)
        .await;
    drop(server);
    report(sync_tray(app, &config).await);
    let handle = app.clone();
    report(tauri::async_runtime::spawn_blocking(move || windows::sync_pill(&handle)).await?);
    if config.desktop.theme != previous.desktop.theme {
        let handle = app.clone();
        let theme = config.desktop.theme.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || windows::sync_theme(&handle, &theme))
            .await;
    }
    let _ = app.emit("quota:config-updated", ());

    let hub = state.hub.clone();
    let mut data_settings = config;
    data_settings.desktop = previous.desktop.clone();
    data_settings.web_server = previous.web_server.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if data_settings != previous {
            hub.force_refresh()
        } else {
            hub.current_dashboard()
        }
    })
    .await?
    .context("配置已保存，本地快照刷新失败")
}

fn validate_config(config: &AppConfig) -> Result<()> {
    if !config.usd_to_cny.is_finite() || config.usd_to_cny <= 0.0 {
        return Err(anyhow!("汇率必须为正数"));
    }
    if config.web_server.port == 0 {
        return Err(anyhow!("WebUI 端口必须在 1 至 65535 之间"));
    }
    for monthly in [
        config.antigravity.custom_monthly_usd,
        config.codex.custom_monthly_usd,
    ]
    .into_iter()
    .flatten()
    {
        if !monthly.is_finite() || monthly < 0.0 {
            return Err(anyhow!("自定义订阅月费必须是非负数"));
        }
    }
    Ok(())
}

pub fn merge_config_edit(
    current: &mut AppConfig,
    base: &AppConfig,
    edited: &AppConfig,
) -> Result<()> {
    let stored = serde_json::to_value(&*current)?;
    let base = serde_json::to_value(base)?;
    let edited = serde_json::to_value(edited)?;
    let resolved = merge_value(Some(&stored), Some(&base), Some(&edited), "配置")?;
    *current = serde_json::from_value(resolved.context("配置不能为空")?)?;
    Ok(())
}

fn merge_value(
    current: Option<&Value>,
    base: Option<&Value>,
    edited: Option<&Value>,
    path: &str,
) -> Result<Option<Value>> {
    if base == edited {
        return Ok(current.cloned());
    }
    if current == base || current == edited {
        return Ok(edited.cloned());
    }
    if let (Some(Value::Object(stored)), Some(Value::Object(base)), Some(Value::Object(edited))) =
        (current, base, edited)
    {
        let mut result = stored.clone();
        for key in base
            .keys()
            .chain(edited.keys().filter(|key| !base.contains_key(*key)))
        {
            match merge_value(
                stored.get(key),
                base.get(key),
                edited.get(key),
                &format!("{path}.{key}"),
            )? {
                Some(value) => {
                    result.insert(key.clone(), value);
                }
                None => {
                    result.remove(key);
                }
            }
        }
        return Ok(Some(Value::Object(result)));
    }
    Err(anyhow!("{path} 已被其他操作修改，请重新加载设置"))
}

pub fn start(app: &AppHandle) {
    let hub = app.state::<AppState>().hub.clone();
    let mut pill_rx = hub.subscribe_pill();
    let mut dashboard_rx = hub.subscribe_dashboard();
    let feed_app = app.clone();
    let feed_hub = hub.clone();
    tauri::async_runtime::spawn(async move {
        let interval = Duration::from_secs(2);
        let mut fullscreen =
            tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        fullscreen.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                message = pill_rx.recv() => match message {
                    Ok(pill) => windows::publish_pill(&feed_app, &pill),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        pill_rx = feed_hub.subscribe_pill();
                        let hub = feed_hub.clone();
                        if let Ok(Ok(pill)) = tauri::async_runtime::spawn_blocking(move || hub.current_pill()).await {
                            windows::publish_pill(&feed_app, &pill);
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                message = dashboard_rx.recv() => match message {
                    Ok(vm) => windows::publish_dashboard(&feed_app, &vm),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        dashboard_rx = feed_hub.subscribe_dashboard();
                        let hub = feed_hub.clone();
                        if let Ok(Ok(vm)) = tauri::async_runtime::spawn_blocking(move || hub.current_dashboard()).await {
                            windows::publish_dashboard(&feed_app, &vm);
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = fullscreen.tick() => {
                    let app = feed_app.clone();
                    if let Ok(result) = tauri::async_runtime::spawn_blocking(move || windows::sync_pill(&app)).await {
                        report(result);
                    }
                }
            }
        }
    });

    if let Some(mut alerts) = hub.take_alerts() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(alert) = alerts.recv().await {
                let app = app.clone();
                let hub = hub.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    let delivery = send_toast(&app, &alert);
                    report(hub.finish_alert(&alert, delivery.is_ok()));
                    report(delivery);
                })
                .await;
            }
        });
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let _lock = state.config_update.lock().await;
        let config = match state.hub.config() {
            Ok(config) => config,
            Err(err) => {
                report(Err(err));
                return;
            }
        };
        report(replace_shortcut(&app, &config.desktop.global_hotkey));
        report(sync_autostart(&app, config.desktop.autostart));
        report(sync_web(&app, &config).await);
        report(sync_tray(&app, &config).await);
        let hub = state.hub.clone();
        let handle = app.clone();
        if let Ok(result) =
            tauri::async_runtime::spawn_blocking(move || windows::show_initial_pill(&handle)).await
        {
            report(result);
        }
        hub.trigger_force_refresh();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use quota_core::config::ModelPriceOverride;

    #[test]
    fn config_edit_preserves_concurrent_changes_and_rejects_overlapping_edits() {
        let base = AppConfig::default();
        let mut edited = base.clone();
        edited.usd_to_cny = 7.0;

        let mut current = base.clone();
        current.web_server.enabled = true;
        current
            .pricing
            .overrides
            .insert("demo".to_owned(), ModelPriceOverride::default());
        merge_config_edit(&mut current, &base, &edited).unwrap();
        assert_eq!(current.usd_to_cny, 7.0);
        assert!(current.web_server.enabled);
        assert!(current.pricing.overrides.contains_key("demo"));

        edited.usd_to_cny = 6.8;
        assert!(merge_config_edit(&mut current, &base, &edited).is_err());
        assert_eq!(current.usd_to_cny, 7.0);
    }
}
