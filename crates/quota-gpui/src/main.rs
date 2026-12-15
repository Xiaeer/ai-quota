#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod assets;
mod backend;
mod coordinator;
mod format;
mod performance;
mod platform;
mod settings;
mod state;
mod theme;
mod tray;
mod views;
#[cfg(feature = "panels")]
#[path = "../../quota-desktop/src/web_server.rs"]
mod web_server;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use gpui::Application;
use quota_core::{QuotaEngine, WatchHub};

use crate::assets::EmbeddedAssets;
use crate::backend::Backend;

// Compile-time choice. The release packager verifies that the light host
// contains neither the main panel nor the embedded browser application.
const WITH_PANELS: bool = cfg!(feature = "panels");

fn log_path() -> PathBuf {
    std::env::temp_dir().join("ai-quota-gpui.log")
}

fn diag_enabled() -> bool {
    std::env::var("AI_QUOTA_GPUI_LOG").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn write_log_line(level: &str, msg: &str) {
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let _ = writeln!(file, "[{ts}] [{level}] {msg}");
    }
}

pub(crate) fn log_info(msg: &str) {
    if diag_enabled() {
        write_log_line("INFO", msg);
    }
}

fn log_error(msg: &str) {
    write_log_line("ERROR", msg);
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_error(&format!("PANIC: {info}"));
        default_hook(info);
    }));
}

fn main() {
    install_panic_hook();
    log_info("starting ai-quota-gpui");

    let _single_instance = match platform::acquire_single_instance() {
        Ok(Some(guard)) => guard,
        Err(err) => {
            log_error(&format!("无法取得桌面单实例锁，{err:#}"));
            return;
        }
        Ok(None) => {
            log_info("another instance is already running, exiting");
            return;
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()
        .expect("初始化 Tokio 运行时失败");

    let (backend, initial_config) = match rt.block_on(async {
        let engine = QuotaEngine::open_default()?;
        let cfg = engine.config.clone();
        let hub = WatchHub::start_deferred(engine)?;
        Ok::<_, anyhow::Error>((Backend::start(hub, &cfg), cfg))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            log_error(&format!("初始化本地账本与 WatchHub 失败: {err:#}"));
            return;
        }
    };
    log_info("WatchHub initialized");

    let handle = rt.handle().clone();
    Application::new()
        .with_assets(EmbeddedAssets)
        .run(move |cx| {
            #[cfg(target_os = "macos")]
            platform::configure_application();
            coordinator::run(cx, initial_config, backend, handle);
        });

    log_info("GPUI event loop returned, shutting down backend runtime");
    rt.shutdown_timeout(Duration::from_millis(350));
}
