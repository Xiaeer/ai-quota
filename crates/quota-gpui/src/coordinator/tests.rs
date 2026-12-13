use super::*;
use crate::{
    assets::{self, EmbeddedAssets},
    backend::start_snapshots,
};
use gpui::{AssetSource, ImageSource, Resource};
use quota_core::ledger::Ledger;
use quota_core::{QuotaEngine, WatchHub};

#[test]
fn embedded_logos_resolve_as_embedded_resources_not_uris() {
    for path in [assets::ANTIGRAVITY_LOGO_PATH, assets::CODEX_LOGO_PATH] {
        match assets::embedded_image(path) {
            ImageSource::Resource(Resource::Embedded(p)) => assert_eq!(p.as_ref(), path),
            _ => panic!("expected Resource::Embedded for {path}"),
        }
        let bytes = EmbeddedAssets
            .load(path)
            .expect("asset load")
            .expect("asset bytes");
        assert!(!bytes.is_empty(), "empty asset for {path}");
        let decoded = image::load_from_memory(&bytes).expect("valid embedded PNG");
        assert!(decoded.width() >= 64 && decoded.height() >= 64);
    }
}

#[tokio::test]
async fn deferred_watch_hub_delivers_fast_snapshot_and_updates_pill_position() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.enabled = false;
    let engine = QuotaEngine::new(
        cfg,
        cfg_path.clone(),
        dir.path().join("pricing.fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();
    let hub = WatchHub::start_deferred(engine).unwrap();

    let (events, mut rx) = mpsc::unbounded_channel();
    start_snapshots(hub.clone(), events);
    let Some(AppEvent::Snapshot(snapshot)) =
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
    else {
        panic!("missing initial snapshot");
    };
    assert!(snapshot.dashboard.revision >= 1);
    assert!(snapshot.pill.providers.is_empty());
    assert!(std::sync::Arc::ptr_eq(&snapshot, &hub.published().unwrap()));
    assert!(tokio::time::timeout(Duration::from_millis(50), rx.recv())
        .await
        .is_err());

    hub.update_pill_position(123, 456).unwrap();
    let saved = hub.config().unwrap();
    assert_eq!(
        (saved.desktop.pill_x, saved.desktop.pill_y),
        (Some(123), Some(456))
    );

    // Toggle pill_hover_popover on an existing config.toml and verify disk persistence.
    let mut next = saved.clone();
    assert!(next.desktop.pill_hover_popover);
    next.desktop.pill_hover_popover = false;
    hub.reload_config(next).unwrap();
    assert!(!hub.config().unwrap().desktop.pill_hover_popover);
    let (reloaded, _) = quota_core::config::load_config(Some(&cfg_path)).unwrap();
    assert!(!reloaded.desktop.pill_hover_popover);
    assert_eq!(
        (reloaded.desktop.pill_x, reloaded.desktop.pill_y),
        (Some(123), Some(456))
    );
}

#[tokio::test]
async fn queued_web_toggles_follow_live_status_and_reject_open_after_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.enabled = false;
    cfg.web_server.port = 0;
    let engine = QuotaEngine::new(
        cfg.clone(),
        dir.path().join("config.toml"),
        dir.path().join("pricing.fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();
    let mut backend = Backend::start(WatchHub::start_deferred(engine).unwrap(), &cfg);
    backend.web.send(WebRequest::Toggle).unwrap();
    backend.web.send(WebRequest::Toggle).unwrap();
    backend.web.send(WebRequest::OpenBrowser).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        for (expected, running, failed) in [
            (WebRequest::Toggle, true, false),
            (WebRequest::Toggle, false, false),
            (WebRequest::OpenBrowser, false, true),
        ] {
            loop {
                if let AppEvent::WebStatus {
                    status,
                    request,
                    error,
                } = backend.events.recv().await.unwrap()
                {
                    assert_eq!(request, expected);
                    assert_eq!(status.running, running);
                    assert_eq!(status.url.is_some(), running);
                    assert_eq!(error.is_some(), failed);
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn hover_recovery_preserves_pending_close_and_reentry_invalidates_it() {
    let mut hover = HoverState::default();
    let rt = tokio::runtime::Handle::current();
    let (tx, mut events) = mpsc::unbounded_channel();
    let start = Instant::now();
    schedule_hover_close(&rt, &mut hover, &tx);
    let generation = hover.close_gen;
    schedule_hover_close(&rt, &mut hover, &tx);
    assert_eq!(hover.close_gen, generation);
    hover.cancel_close();
    let Some(AppEvent::HoverCloseFired(fired)) =
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
    else {
        panic!("missing scheduled close event");
    };
    assert!(start.elapsed() >= POPOVER_HOVER_CLOSE_DELAY);
    assert_ne!(hover.close_gen, fired);
    assert!(!hover.close_pending);
}

#[test]
fn quit_waits_for_saves_and_requires_confirmation_on_timeout_or_failure() {
    assert_eq!(
        quit_decision(Duration::ZERO, true, None),
        QuitDecision::Wait
    );
    assert!(matches!(
        quit_decision(SAVE_TIMEOUT, true, None),
        QuitDecision::Confirm(_)
    ));
    assert_eq!(
        quit_decision(Duration::ZERO, false, Some("write failed")),
        QuitDecision::Confirm("write failed")
    );
    assert_eq!(
        quit_decision(Duration::ZERO, false, None),
        QuitDecision::Exit
    );
}

#[tokio::test]
async fn failed_write_can_retry_and_only_the_latest_revision_finishes_saving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.enabled = false;
    let engine = QuotaEngine::new(
        cfg.clone(),
        path.clone(),
        dir.path().join("pricing.fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();
    let hub = WatchHub::start_deferred(engine).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut settings = crate::settings::SettingsWriter::start(hub.clone(), &cfg, tx);
    std::fs::write(&path, "[invalid").unwrap();
    cfg.desktop.theme = "light".to_owned();
    settings.save(&cfg);
    let Some(AppEvent::SettingsSaved { revision, error }) = rx.recv().await else {
        panic!("missing failed save");
    };
    assert!(error.is_some());
    assert!(settings.acknowledge(revision));
    assert_eq!(hub.config().unwrap().desktop.theme, "dark");

    std::fs::write(&path, "usdToCny = 7.0\n").unwrap();
    settings.save(&cfg);
    cfg.web_server.enabled = true;
    cfg.desktop.pill_x = Some(456);
    cfg.desktop.pill_y = Some(678);
    settings.save(&cfg);
    assert!(!settings.acknowledge(revision));
    assert!(settings.pending);
    while settings.pending {
        let Some(AppEvent::SettingsSaved { revision, error }) = rx.recv().await else {
            panic!("missing saved preferences");
        };
        assert_eq!(error, None);
        settings.acknowledge(revision);
    }
    let (saved, _) = quota_core::load_config(Some(&path)).unwrap();
    assert_eq!(saved.usd_to_cny, 7.0);
    assert_eq!(saved.desktop, cfg.desktop);
    assert!(saved.web_server.enabled);
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Windows desktop GPU session (single Application per process)"]
fn gpui_windows_lifecycle_smoke() {
    use crate::views::{pill::PillView, popover::PopoverView};
    use crate::win32::{PILL_HEIGHT, PILL_WIDTH_QUOTA};
    use gpui::Application;

    let start = Instant::now();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.antigravity.cli_dir = Some(dir.path().join("agy-cli"));
    cfg.antigravity.app_dir = Some(dir.path().join("agy-app"));
    cfg.antigravity.live_file = Some(dir.path().join("agy-live.json"));
    cfg.codex.codex_home = Some(dir.path().join("codex"));
    cfg.desktop.global_hotkey.clear();
    cfg.desktop.pill_hide_fullscreen = false;
    cfg.desktop.pill_hover_popover = false;
    cfg.web_server.enabled = true;
    cfg.web_server.port = 0;
    quota_core::save_config(&cfg_path, &cfg).unwrap();
    let lock = std::fs::File::options()
        .read(true)
        .write(true)
        .open(cfg_path.with_added_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    let backend = rt.block_on(async {
        let engine = QuotaEngine::new(
            cfg.clone(),
            cfg_path.clone(),
            dir.path().join("pricing.fetched.toml"),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        Backend::start(WatchHub::start_deferred(engine).unwrap(), &cfg)
    });
    let handle = rt.handle().clone();
    let (report, results) = std::sync::mpsc::channel();
    Application::new()
        .with_assets(EmbeddedAssets)
        .run(move |cx| {
            let store = run(cx, cfg, backend, handle.clone());
            let pill = cx
                .windows()
                .into_iter()
                .find_map(|w| w.downcast::<PillView>())
                .unwrap();
            let popover = cx
                .windows()
                .into_iter()
                .find_map(|w| w.downcast::<PopoverView>())
                .unwrap();
            let commands = store.read(cx).tx.clone();
            commands
                .send(HostCommand::TogglePopover {
                    anchor: None,
                    toggle: false,
                    activate: false,
                })
                .unwrap();
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(420))
                    .await;
                let (ready, measured, resizes) = cx
                    .read_entity(&store, |s, _| {
                        (
                            s.snapshot.is_some() && s.web_status.running && s.popover_visible,
                            s.measured_popover_height,
                            s.resize_count,
                        )
                    })
                    .unwrap();
                let bounds = |cx: &mut AsyncApp, handle: gpui::AnyWindowHandle| {
                    let rect = win32::window_rect(window_hwnd(cx, handle).unwrap()).unwrap();
                    let scale = window_scale(cx, handle);
                    let viewport = cx
                        .update_window(handle, |_, w, _| w.viewport_size())
                        .unwrap();
                    let width: f32 = viewport.width.into();
                    let height: f32 = viewport.height.into();
                    let matches = (width - rect.width as f32 / scale).abs() <= 1.0
                        && (height - rect.height as f32 / scale).abs() <= 1.0;
                    (rect, width, height, matches)
                };
                let pill = bounds(cx, pill.into());
                let popover = bounds(cx, popover.into());
                report
                    .send((ready, measured, resizes, pill, popover))
                    .unwrap();

                // Both writes must survive a delayed disk lock and immediate exit.
                commands
                    .send(HostCommand::ChangePreference(Preference::CycleTheme))
                    .unwrap();
                commands.send(HostCommand::ToggleWebServer).unwrap();
                commands.send(HostCommand::Quit).unwrap();
                handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(780)).await;
                    drop(lock);
                });
            })
            .detach();
        });
    let (ready, measured, resizes, pill, popover) = results.recv().unwrap();
    println!("SMOKE: ready={ready} measured={measured:?} resizes={resizes} pill={pill:?} popover={popover:?} elapsed={:?}", start.elapsed());
    assert!(ready && pill.3 && popover.3);
    assert!((pill.1 - PILL_WIDTH_QUOTA).abs() <= 1.0 && (pill.2 - PILL_HEIGHT).abs() <= 1.0);
    assert!((popover.1 - POPOVER_WIDTH).abs() <= 1.0);
    assert!(measured.is_some_and(|h| (400.0..=740.0).contains(&h)));
    assert!(resizes <= 2);
    assert_eq!(popover.0.overlap_area(pill.0), 0);
    let (saved, _) = quota_core::load_config(Some(&cfg_path)).unwrap();
    assert_eq!(saved.desktop.theme, "light");
    assert!(!saved.web_server.enabled);
    rt.shutdown_timeout(Duration::from_millis(350));
    assert!(start.elapsed() < Duration::from_secs(3));
}
