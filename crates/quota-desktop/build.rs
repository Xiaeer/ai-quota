#[path = "../frontend_build.rs"]
mod frontend_build;

fn main() {
    frontend_build::prepare();

    // The installer hook builds the sidecar after the host is compiled. Keep
    // Tauri's Cargo build helper from trying to copy it over the CLI target.
    let overlay = std::env::var("TAURI_CONFIG").unwrap_or_else(|_| "{}".to_owned());
    let mut overlay: serde_json::Value =
        serde_json::from_str(&overlay).expect("无效的 TAURI_CONFIG");
    overlay["bundle"]["externalBin"] = serde_json::Value::Null;
    std::env::set_var("TAURI_CONFIG", overlay.to_string());

    let manifest = tauri_build::AppManifest::new().commands(&[
        "get_dashboard_snapshot",
        "get_session_requests",
        "get_pill_snapshot",
        "force_refresh",
        "get_config",
        "get_desktop_preferences",
        "save_config",
        "get_effective_pricing",
        "save_pricing_override",
        "delete_pricing_override",
        "preview_official_pricing_update",
        "apply_pricing_update",
        "setup_agy_statusline",
        "toggle_popover",
        "focus_popover",
        "hide_popover",
        "resize_popover",
        "open_dashboard",
        "toggle_pill",
        "set_pill_hovered",
        "update_pill_drag",
        "set_popover_hovered",
        "show_pill_menu",
        "get_web_server_status",
        "toggle_web_server",
        "open_external_url",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("构建桌面宿主权限清单失败");
}
