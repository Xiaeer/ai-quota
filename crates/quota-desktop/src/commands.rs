use anyhow::{anyhow, Context};
use quota_core::config::DesktopConfig;
use quota_core::pricing::{is_valid_override, normalize_model_id};
use quota_core::providers::antigravity::{
    configure_agy_statusline, default_agy_settings_path, statusline_command,
};
use quota_core::{
    AppConfig, DashboardViewModel, EffectivePricingRow, PillSnapshot, PricingDiffReport,
    SessionRequestsPage, SessionRequestsQuery,
};
use tauri::{AppHandle, State, Url, WebviewWindow};
use tauri_plugin_opener::OpenerExt;

use crate::desktop::{self, AppState};
use crate::web_server::WebServerStatus;
use crate::windows::{self, PopoverAnchor};

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| err.to_string())
}

#[tauri::command]
pub async fn get_dashboard_snapshot(
    state: State<'_, AppState>,
) -> Result<DashboardViewModel, String> {
    let hub = state.hub.clone();
    blocking(move || hub.current_dashboard()).await
}

#[tauri::command]
pub async fn get_session_requests(
    state: State<'_, AppState>,
    query: SessionRequestsQuery,
) -> Result<SessionRequestsPage, String> {
    let hub = state.hub.clone();
    blocking(move || hub.session_requests(&query)).await
}

#[tauri::command]
pub async fn get_pill_snapshot(state: State<'_, AppState>) -> Result<PillSnapshot, String> {
    let hub = state.hub.clone();
    blocking(move || hub.current_pill()).await
}

#[tauri::command]
pub async fn force_refresh(state: State<'_, AppState>) -> Result<DashboardViewModel, String> {
    let hub = state.hub.clone();
    blocking(move || hub.force_refresh()).await
}

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> Result<AppConfig, String> {
    let hub = state.hub.clone();
    blocking(move || hub.config()).await
}

#[tauri::command]
pub async fn get_desktop_preferences(state: State<'_, AppState>) -> Result<DesktopConfig, String> {
    let hub = state.hub.clone();
    blocking(move || Ok(hub.config()?.desktop)).await
}

#[tauri::command]
pub async fn save_config(
    app: AppHandle,
    base_config: AppConfig,
    new_config: AppConfig,
) -> Result<DashboardViewModel, String> {
    desktop::update_config(&app, |config| {
        desktop::merge_config_edit(config, &base_config, &new_config)
    })
    .await
    .map_err(|err| format!("{err:#}"))
}

#[tauri::command]
pub async fn get_effective_pricing(
    state: State<'_, AppState>,
) -> Result<Vec<EffectivePricingRow>, String> {
    let hub = state.hub.clone();
    blocking(move || hub.effective_pricing()).await
}

#[tauri::command]
pub async fn save_pricing_override(
    app: AppHandle,
    model_id: String,
    price_override: PriceOverrideEdit,
) -> Result<DashboardViewModel, String> {
    if normalize_model_id(&model_id).is_empty() {
        return Err("模型 ID 不能为空".to_string());
    }
    desktop::edit_config(&app, move |config, pricing| {
        let key = pricing.canonical_model_id(&model_id);
        let overrides = &mut config.pricing.overrides;
        let mut rates = overrides
            .iter()
            .filter(|(model, rates)| {
                pricing.canonical_model_id(model) == key && is_valid_override(rates)
            })
            .max_by_key(|(model, _)| normalize_model_id(model) == key)
            .map(|(_, rates)| rates.clone())
            .unwrap_or_default();
        rates.input_per_m = price_override.input_per_m;
        rates.cache_read_per_m = price_override.cache_read_per_m;
        rates.output_per_m = price_override.output_per_m;
        overrides.retain(|model, _| pricing.canonical_model_id(model) != key);
        overrides.insert(key, rates);
        Ok(())
    })
    .await
    .map_err(|err| err.to_string())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PriceOverrideEdit {
    input_per_m: f64,
    cache_read_per_m: f64,
    output_per_m: f64,
}

#[tauri::command]
pub async fn delete_pricing_override(
    app: AppHandle,
    model_id: String,
) -> Result<DashboardViewModel, String> {
    desktop::edit_config(&app, move |config, pricing| {
        let key = pricing.canonical_model_id(&model_id);
        config
            .pricing
            .overrides
            .retain(|model, _| pricing.canonical_model_id(model) != key);
        Ok(())
    })
    .await
    .map_err(|err| err.to_string())
}

#[tauri::command]
pub async fn preview_official_pricing_update(
    state: State<'_, AppState>,
) -> Result<PricingDiffReport, String> {
    let hub = state.hub.clone();
    blocking(move || hub.preview_pricing_update()).await
}

#[tauri::command]
pub async fn apply_pricing_update(
    state: State<'_, AppState>,
    proposed_toml: String,
    file_version: String,
) -> Result<DashboardViewModel, String> {
    let hub = state.hub.clone();
    blocking(move || hub.apply_pricing_update(&proposed_toml, &file_version)).await
}

#[tauri::command]
pub async fn setup_agy_statusline(
    state: State<'_, AppState>,
    uninstall: bool,
) -> Result<String, String> {
    let hub = state.hub.clone();
    blocking(move || {
        let settings_path = default_agy_settings_path();
        let command = if uninstall {
            None
        } else {
            let live = hub.config()?.antigravity.resolved_live_file();
            Some(statusline_command(&resolve_sibling_cli()?, &live)?)
        };
        let message =
            configure_agy_statusline(&settings_path, command.as_deref(), true, uninstall)?;
        hub.trigger_force_refresh();
        Ok(message)
    })
    .await
}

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

#[tauri::command]
pub async fn toggle_popover(
    app: AppHandle,
    state: State<'_, AppState>,
    keyboard: Option<bool>,
    pointer_type: Option<String>,
) -> Result<(), String> {
    let hub = state.hub.clone();
    blocking(move || {
        let direct_input = keyboard.unwrap_or_default()
            || matches!(pointer_type.as_deref(), Some("touch" | "pen"));
        if !direct_input && hub.config()?.desktop.pill_hover_popover {
            return Ok(());
        }
        windows::show_popover(&app, PopoverAnchor::Pill, true, true)
    })
    .await
}

#[tauri::command]
pub async fn focus_popover(app: AppHandle) -> Result<(), String> {
    blocking(move || windows::focus_popover(&app)).await
}

#[tauri::command]
pub async fn hide_popover(app: AppHandle) -> Result<(), String> {
    blocking(move || windows::hide_popover(&app)).await
}

#[tauri::command]
pub async fn resize_popover(app: AppHandle, content_height: u32) -> Result<(), String> {
    blocking(move || windows::resize_popover(&app, content_height)).await
}

#[tauri::command]
pub async fn open_dashboard(app: AppHandle) -> Result<(), String> {
    blocking(move || windows::open_dashboard(&app)).await
}

#[tauri::command]
pub async fn toggle_pill(app: AppHandle, visible: bool) -> Result<(), String> {
    desktop::update_config(&app, |config| {
        config.desktop.show_pill = visible;
        Ok(())
    })
    .await
    .map(|_| ())
    .map_err(|err| err.to_string())
}

#[tauri::command]
pub async fn set_pill_hovered(
    app: AppHandle,
    hovered: bool,
    allow_preview: Option<bool>,
) -> Result<(), String> {
    blocking(move || windows::set_pill_hovered(&app, hovered, allow_preview.unwrap_or(true))).await
}

#[tauri::command]
pub async fn update_pill_drag(
    window: WebviewWindow,
    update: windows::PillDragUpdate,
) -> Result<(), String> {
    blocking(move || windows::update_pill_drag(&window, update)).await
}

#[tauri::command]
pub async fn set_popover_hovered(app: AppHandle, hovered: bool) -> Result<(), String> {
    blocking(move || windows::set_popover_hovered(&app, hovered)).await
}

#[tauri::command]
pub async fn show_pill_menu(app: AppHandle) -> Result<(), String> {
    blocking(move || windows::show_pill_menu(&app)).await
}

#[tauri::command]
pub async fn get_web_server_status(app: AppHandle) -> Result<WebServerStatus, String> {
    desktop::web_status(&app)
        .await
        .map_err(|err| err.to_string())
}

#[tauri::command]
pub async fn toggle_web_server(
    app: AppHandle,
    enabled: bool,
    port: u16,
) -> Result<WebServerStatus, String> {
    desktop::update_config(&app, |config| {
        config.web_server.enabled = enabled;
        config.web_server.port = port;
        Ok(())
    })
    .await
    .map_err(|err| err.to_string())?;
    get_web_server_status(app).await
}

#[tauri::command]
pub fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    let url = Url::parse(&url).map_err(|err| err.to_string())?;
    let allowed = url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && (url.scheme() == "https"
            || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1")));
    if !allowed {
        return Err("仅允许打开 HTTPS 或本地 127.0.0.1 地址".to_string());
    }
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|err| err.to_string())
}
