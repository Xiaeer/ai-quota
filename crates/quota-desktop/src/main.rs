#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod desktop;
mod notify;
#[cfg(windows)]
mod taskbar;
mod vibrancy;
mod web_server;
mod windows;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use desktop::{AppState, TrayControls};
use quota_core::{QuotaEngine, WatchHub};
use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_global_shortcut::ShortcutState;
use windows::PopoverAnchor;

fn activate_pending(app: &AppHandle, pending: &AtomicBool) {
    if app.try_state::<TrayControls>().is_some() && pending.swap(false, Ordering::AcqRel) {
        windows::run(app, |app| {
            windows::show_popover(app, PopoverAnchor::Pill, false, false)
        });
    }
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("初始化 Tokio 运行时失败");
    tauri::async_runtime::set(runtime.handle().clone());
    let _runtime_guard = runtime.enter();

    let pending = Arc::new(AtomicBool::new(false));
    let activation = Arc::clone(&pending);
    let builder = tauri::Builder::default().plugin(tauri_plugin_single_instance::init(
        move |app, _args, _cwd| {
            activation.store(true, Ordering::Release);
            activate_pending(app, &activation);
        },
    ));
    #[cfg(not(target_os = "windows"))]
    let builder = builder.plugin(tauri_plugin_notification::init());

    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _, event| {
                    if event.state == ShortcutState::Pressed {
                        windows::run(app, |app| {
                            windows::show_popover(app, PopoverAnchor::Pill, true, false)
                        });
                    }
                })
                .build(),
        )
        .on_menu_event(desktop::on_menu)
        .invoke_handler(tauri::generate_handler![
            commands::get_dashboard_snapshot,
            commands::get_session_requests,
            commands::get_pill_snapshot,
            commands::force_refresh,
            commands::get_config,
            commands::get_desktop_preferences,
            commands::save_config,
            commands::get_effective_pricing,
            commands::save_pricing_override,
            commands::delete_pricing_override,
            commands::preview_official_pricing_update,
            commands::apply_pricing_update,
            commands::setup_agy_statusline,
            commands::toggle_popover,
            commands::focus_popover,
            commands::hide_popover,
            commands::resize_popover,
            commands::open_dashboard,
            commands::toggle_pill,
            commands::set_pill_hovered,
            commands::update_pill_drag,
            commands::set_popover_hovered,
            commands::show_pill_menu,
            commands::get_web_server_status,
            commands::toggle_web_server,
            commands::open_external_url,
        ])
        .setup(move |app| {
            let hub = WatchHub::start_deferred(QuotaEngine::open_default()?)?;
            let config = hub.config()?;
            app.manage(AppState::new(hub));
            desktop::setup_tray(app.handle(), &config)?;
            desktop::start(app.handle());
            activate_pending(app.handle(), &pending);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("运行 AI Quota 桌面应用失败");
}
