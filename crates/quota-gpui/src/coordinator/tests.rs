#[cfg(windows)]
use super::windows::window_scale;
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

#[cfg(not(feature = "panels"))]
#[tokio::test]
async fn lite_keeps_web_preference_without_starting_panel_workers() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.enabled = false;
    cfg.web_server.enabled = true;
    cfg.web_server.port = 0;
    let engine = QuotaEngine::new(
        cfg.clone(),
        dir.path().join("config.toml"),
        dir.path().join("pricing.fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();
    let mut backend = Backend::start(WatchHub::start_deferred(engine).unwrap(), &cfg);
    assert!(backend.web.is_closed());
    assert!(backend.rpc.is_closed());
    let (commands, _) = mpsc::unbounded_channel();
    let store = QuotaStore::new(cfg, commands);
    assert!(store.config.web_server.enabled);
    assert!(!store.web_status.running);
    assert!(!store.writes_pending());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !matches!(backend.events.recv().await.unwrap(), AppEvent::Snapshot(_)) {}
    })
    .await
    .unwrap();
}

#[cfg(feature = "panels")]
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

#[cfg(feature = "panels")]
#[tokio::test]
async fn panel_rpc_saves_full_config_merges_and_mutates_pricing_overrides() {
    use quota_core::model::{ProviderId, SessionRequestsQuery};
    use quota_core::pricing::PriceOverrideEdit;

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.enabled = false;
    cfg.web_server.port = 37829;
    cfg.pricing.overrides.insert(
        "claude-5.5-opus".into(),
        quota_core::config::ModelPriceOverride {
            input_per_m: 2.0,
            cache_write_per_m: Some(5.0),
            long_context_threshold: Some(128_000),
            long_output_per_m: Some(20.0),
            ..Default::default()
        },
    );
    let engine = QuotaEngine::new(
        cfg.clone(),
        cfg_path.clone(),
        dir.path().join("pricing.fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();
    let hub = WatchHub::start_deferred(engine).unwrap();
    let mut backend = Backend::start(hub.clone(), &cfg);

    // 1. Load effective pricing
    backend.rpc.send(PanelRpc::LoadEffectivePricing).unwrap();
    let initial_rows = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let AppEvent::EffectivePricingLoaded { rows } = backend.events.recv().await.unwrap()
            {
                return rows.unwrap().1;
            }
        }
    })
    .await
    .unwrap();
    assert!(!initial_rows.is_empty());

    // 2. Save full config edit
    let mut edited = cfg.clone();
    edited.usd_to_cny = 7.12;
    edited.alerts.low_quota_threshold_pct = 22.0;
    backend
        .rpc
        .send(PanelRpc::SaveFullConfig {
            base: Box::new(cfg.clone()),
            edited: Box::new(edited.clone()),
        })
        .unwrap();
    let saved = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let AppEvent::FullConfigSaved { result } = backend.events.recv().await.unwrap() {
                let (saved, _, warning) = result.unwrap();
                assert_eq!(warning, None);
                return *saved;
            }
        }
    })
    .await
    .unwrap();
    assert!((saved.usd_to_cny - 7.12).abs() < 1e-6);
    assert!((saved.alerts.low_quota_threshold_pct - 22.0).abs() < 1e-6);

    // 3. Save & Delete custom pricing override
    backend
        .rpc
        .send(PanelRpc::SavePricingOverride {
            model_id: "demo-custom-model".to_owned(),
            override_price: PriceOverrideEdit {
                input_per_m: 1.5,
                cache_read_per_m: 0.25,
                output_per_m: 6.0,
            },
        })
        .unwrap();
    let rows_after_add = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let AppEvent::PricingMutationDone { result } = backend.events.recv().await.unwrap() {
                let (_, _, warning) = result.unwrap();
                assert_eq!(warning, None);
                return hub.effective_pricing().unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert!(rows_after_add
        .iter()
        .any(|r| r.model_id == "demo-custom-model" && r.source == "override"));

    backend
        .rpc
        .send(PanelRpc::DeletePricingOverride {
            model_id: "demo-custom-model".to_owned(),
        })
        .unwrap();
    let rows_after_del = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let AppEvent::PricingMutationDone { result } = backend.events.recv().await.unwrap() {
                let (_, _, warning) = result.unwrap();
                assert_eq!(warning, None);
                return hub.effective_pricing().unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert!(!rows_after_del
        .iter()
        .any(|r| r.model_id == "demo-custom-model"));

    // The UI submits only the three editable rates. Aliases and hidden rates must survive.
    let edited = hub
        .edit_pricing_override(
            "anthropic/claude-5.5-opus",
            Some(PriceOverrideEdit {
                input_per_m: 4.0,
                cache_read_per_m: 0.3,
                output_per_m: 12.0,
            }),
        )
        .unwrap();
    assert_eq!(edited.overrides.len(), 1);
    let rates = &edited.overrides["claude-opus-5.5"];
    assert_eq!(rates.input_per_m, 4.0);
    assert_eq!(rates.cache_write_per_m, Some(5.0));
    assert_eq!(rates.long_context_threshold, Some(128_000));
    assert_eq!(rates.long_output_per_m, Some(20.0));
    assert!(hub
        .edit_pricing_override("claude-5.5-opus", None)
        .unwrap()
        .overrides
        .is_empty());
    assert!(hub.edit_pricing_override("models/", None).is_err());

    // 4. Load session requests (empty ledger returns Ok empty page)
    backend
        .rpc
        .send(PanelRpc::LoadSessionRequests {
            request_id: 99,
            query: SessionRequestsQuery {
                provider: ProviderId::Codex,
                session_id: "nonexistent".to_owned(),
                before: None,
            },
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let AppEvent::SessionRequestsLoaded { request_id, page } =
                backend.events.recv().await.unwrap()
            {
                assert_eq!(request_id, 99);
                assert!(page.unwrap().items.is_empty());
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[cfg(target_os = "windows")]
async fn exercise_panel(
    cx: &mut AsyncApp,
    store: &Entity<QuotaStore>,
    commands: &mpsc::UnboundedSender<HostCommand>,
    lock: &std::fs::File,
    config_path: &std::path::Path,
) -> bool {
    use crate::views::panel::PanelTab;
    use gpui::Focusable;
    use quota_core::model::{CurrencyMode, ProviderId};
    use std::os::windows::fs::OpenOptionsExt;

    let panel = cx
        .update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|w| w.downcast::<MainPanelView>())
        })
        .unwrap()
        .unwrap();
    let panel_hwnd = native_handle(cx, panel.into()).unwrap();
    let mut rect = platform::window_rect(&panel_hwnd).unwrap();
    rect.width = (platform::MAIN_PANEL_MIN_WIDTH * window_scale(cx, panel.into())) as i32;
    platform::set_main_window_rect(&panel_hwnd, rect);
    panel
        .update(cx, |view, _, cx| {
            view.radar_provider = ProviderId::Codex;
            view.set_tab(PanelTab::Radar, cx);
        })
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(130))
        .await;
    // At minimum width a horizontal scroll wrapper used to leave only the header visible.
    let cycle_fits = panel
        .update(cx, |view, window, _| {
            view.cycle_list.bounds_for_item(0).is_some_and(|row| {
                row.size.width > gpui::px(0.0)
                    && row.size.height > gpui::px(0.0)
                    && row.right() <= window.viewport_size().width
            })
        })
        .unwrap();
    panel
        .update(cx, |view, _, cx| {
            view.set_tab(PanelTab::Providers, cx);
            view.toggle_session_requests(ProviderId::Codex, "smoke-session".into(), cx);
        })
        .unwrap();
    let revision = panel
        .read_with(cx, |view, _| view.session_revision)
        .unwrap();
    commands.send(HostCommand::ForceRefresh).unwrap();
    let mut page_ok = false;
    for _ in 0..40 {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        page_ok = panel
            .read_with(cx, |view, cx| {
                let state = view.store.read(cx);
                view.session_revision > revision
                    && state
                        .session_page
                        .as_ref()
                        .is_some_and(|p| matches!(p, Ok(p) if p.items.len() == 1))
            })
            .unwrap();
        if page_ok {
            break;
        }
    }
    panel
        .update(cx, |view, _, cx| {
            view.set_tab(PanelTab::Settings, cx);
            view.toggle_select("set-currency", cx);
            view.draft.currency = CurrencyMode::Cny;
            view.draft.desktop.window_cache.panel_seconds = 15;
            view.draft.desktop.window_cache.popover_seconds = 0;
            view.prefill_pricing_override("smoke-model", 1.0, 0.2, 3.0, cx);
            view.submit_pricing_override(cx);
        })
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(130))
        .await;
    let focus_ok = panel
        .update(cx, |view, window, cx| {
            let first = view.settings_inputs().usd_to_cny.read(cx).focus_handle(cx);
            let second = view
                .settings_inputs()
                .global_hotkey
                .read(cx)
                .focus_handle(cx);
            window.focus(&first);
            window.focus_next();
            let advanced = second.is_focused(window);
            window.focus_prev();
            advanced && first.is_focused(window) && view.compact
        })
        .unwrap();
    commands
        .send(HostCommand::ChangePreference(Preference::CycleTheme))
        .unwrap();
    commands.send(HostCommand::ToggleWebServer).unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(180))
        .await;
    let concurrent = cx
        .read_entity(store, |s, _| {
            s.config_writes == 1 && !s.web_status.running && s.config.desktop.theme == "light"
        })
        .unwrap();
    lock.unlock().unwrap();
    for _ in 0..40 {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        if cx
            .read_entity(store, |s, _| {
                !s.writes_pending()
                    && s.effective_pricing
                        .iter()
                        .any(|r| r.model_id == "smoke-model")
            })
            .unwrap()
        {
            break;
        }
    }
    let kept_draft = panel
        .read_with(cx, |view, cx| {
            view.is_draft_dirty(cx)
                && view.draft.currency == CurrencyMode::Cny
                && view.store.read(cx).config.desktop.theme == "light"
                && view
                    .store
                    .read(cx)
                    .effective_pricing
                    .iter()
                    .any(|r| r.model_id == "smoke-model")
        })
        .unwrap();
    // Deny reads of the temporary config so that both a preference write and its
    // first retry fail. A later panel save must persist the preference as well.
    let exclusive = std::fs::File::options()
        .read(true)
        .share_mode(0)
        .open(config_path)
        .unwrap();
    commands
        .send(HostCommand::ChangePreference(
            Preference::TogglePillHoverPopover,
        ))
        .unwrap();
    for _ in 0..40 {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        if cx
            .read_entity(store, |s, _| s.save_error.is_some())
            .unwrap()
        {
            break;
        }
    }
    panel
        .update(cx, |view, _, cx| {
            view.settings_inputs()
                .web_port
                .update(cx, |input, cx| input.set_value("37821", cx));
            view.submit_settings_save(cx);
        })
        .unwrap();
    let mut protected = false;
    for _ in 0..40 {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        protected = panel
            .read_with(cx, |view, cx| {
                let s = view.store.read(cx);
                s.save_error.is_some()
                    && s.write_error.is_some()
                    && !s.writes_pending()
                    && s.last_full_config_save_id == 0
                    && view.is_draft_dirty(cx)
            })
            .unwrap();
        if protected {
            break;
        }
    }
    drop(exclusive);
    lock.lock().unwrap();
    panel
        .update(cx, |view, _, cx| {
            view.store
                .update(cx, |s, _| s.currency_override = Some(CurrencyMode::Usd));
            view.submit_settings_save(cx);
            view.draft.desktop.pill_auto_dock = false;
        })
        .unwrap();
    commands
        .send(HostCommand::ChangePreference(Preference::TogglePillMode))
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(120))
        .await;
    lock.unlock().unwrap();
    for _ in 0..40 {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        if cx
            .read_entity(store, |s, _| {
                s.last_full_config_save_id > 0 && s.config.desktop.pill_mode == "quota-tps"
            })
            .unwrap()
        {
            break;
        }
    }
    let recovered = protected
        && cx
            .read_entity(store, |s, _| {
                s.save_error.is_none()
                    && s.write_error.is_none()
                    && s.config.desktop.pill_hover_popover
            })
            .unwrap();
    let kept_edits = panel
        .read_with(cx, |view, cx| {
            !view.draft.desktop.pill_auto_dock
                && view.is_draft_dirty(cx)
                && view.store.read(cx).active_currency() == CurrencyMode::Cny
        })
        .unwrap();
    println!(
        "PANEL: cycle_fits={cycle_fits} requests={page_ok} tab_focus={focus_ok} concurrent={concurrent} draft={kept_draft} edits={kept_edits} recovered={recovered}"
    );
    cycle_fits && page_ok && focus_ok && concurrent && kept_draft && kept_edits && recovered
}

#[cfg(windows)]
async fn exercise_taskbar_order(
    cx: &mut AsyncApp,
    pill: gpui::WindowHandle<crate::views::pill::PillView>,
    store: &Entity<QuotaStore>,
) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetForegroundWindow, SetWindowPos, WindowFromPoint, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    };

    // Only move the test pill. Never change Explorer's windows or the user's pointer.
    let taskbar = unsafe { FindWindowW(windows_sys::w!("Shell_TrayWnd"), std::ptr::null()) };
    let Some(bar) = platform::window_rect(&(taskbar as isize)) else {
        println!("TASKBAR: no Explorer taskbar, skipping");
        return true;
    };
    let (screen, _) = platform::monitor_bounds_for_window(Some(&(taskbar as isize)), None);
    let point = POINT {
        x: bar.x + bar.width / 2,
        y: bar.center_y(),
    };
    if !screen.contains(point.x, point.y) {
        println!("TASKBAR: auto-hidden, skipping");
        return true;
    }

    let hwnd = native_handle(cx, pill.into()).unwrap();
    let original = platform::window_rect(&hwnd).unwrap();
    let previous = cx
        .update_entity(store, |s, _| {
            let d = &mut s.config.desktop;
            let old = (d.pill_x, d.pill_y);
            d.pill_x = Some((point.x - original.width / 2).max(screen.x));
            d.pill_y = Some((point.y - original.height / 2).max(screen.y));
            old
        })
        .unwrap();
    sync_pill_geometry(cx, &pill, store, true, false);
    let dropped = platform::window_rect(&hwnd).unwrap();
    // Reproduce Explorer putting the taskbar ahead of the pill after the native move loop.
    let moved = unsafe {
        SetWindowPos(
            hwnd as _,
            taskbar,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
        )
    };
    let obscured = moved != 0 && unsafe { WindowFromPoint(point) } as isize != hwnd;
    cx.background_executor()
        .timer(Duration::from_millis(200))
        .await;
    let hit = unsafe { WindowFromPoint(point) } as isize == hwnd;
    let stayed = platform::window_rect(&hwnd) == Some(dropped);
    let inactive = unsafe { GetForegroundWindow() } as isize != hwnd;
    cx.update_entity(store, |s, _| {
        (s.config.desktop.pill_x, s.config.desktop.pill_y) = previous;
    })
    .unwrap();
    sync_pill_geometry(cx, &pill, store, false, false);
    println!("TASKBAR: obscured={obscured} hit={hit} stayed={stayed} inactive={inactive}");
    obscured && hit && stayed && inactive
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Windows desktop GPU session (single Application per process)"]
fn gpui_windows_lifecycle_smoke() {
    use crate::platform::{PILL_HEIGHT, PILL_WIDTH_QUOTA, POPOVER_WIDTH};
    use crate::views::{pill::PillView, popover::PopoverView};
    use gpui::Application;
    use quota_core::model::{CurrencyMode, ProviderId, UsageEvent, WeeklyCycleRecord};
    use quota_core::providers::{codex::CodexProvider, QuotaProvider};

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
    cfg.desktop.window_cache.popover_seconds = -1;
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
        let mut ledger = Ledger::open_in_memory().unwrap();
        let scope = CodexProvider::from_config(&cfg.codex).scope_key();
        let now = chrono::Utc::now().timestamp_millis();
        ledger
            .upsert_weekly_cycle_scoped(
                &scope,
                &WeeklyCycleRecord {
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    cycle_start_ms: now - 8 * 86_400_000,
                    cycle_end_ms: now - 86_400_000,
                    max_used_percent: 30.0,
                    used_input_tokens: 300_000,
                    used_cost_usd: 10.0,
                    updated_at_ms: now,
                    ..Default::default()
                },
            )
            .unwrap();
        ledger
            .upsert_usage_events_scoped(
                &scope,
                &[UsageEvent {
                    id: "smoke-request".into(),
                    provider: ProviderId::Codex,
                    source: "rollout".into(),
                    session_id: "smoke-session".into(),
                    session_title: None,
                    timestamp_ms: now - 60_000,
                    model: "gpt-5.4".into(),
                    service_tier: Default::default(),
                    uncached_input_tokens: 100,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 20,
                    reasoning_tokens: 0,
                    duration_ms: Some(1000.0),
                    output_duration_ms: Some(900.0),
                    response_end_ms: None,
                    response_received_at_ms: None,
                    limit_ids: vec!["codex".into()],
                    source_path: "smoke.jsonl".into(),
                    source_line: 1,
                }],
            )
            .unwrap();
        let engine = QuotaEngine::new(
            cfg.clone(),
            cfg_path.clone(),
            dir.path().join("pricing.fetched.toml"),
            ledger,
        )
        .unwrap();
        Backend::start(WatchHub::start_deferred(engine).unwrap(), &cfg)
    });
    let handle = rt.handle().clone();
    let (report, results) = std::sync::mpsc::channel();
    let panel_config_path = cfg_path.clone();
    Application::new()
        .with_assets(EmbeddedAssets)
        .run(move |cx| {
            let store = run(cx, cfg, backend, handle.clone());
            let pill = cx
                .windows()
                .into_iter()
                .find_map(|w| w.downcast::<PillView>())
                .unwrap();
            assert!(cx
                .windows()
                .into_iter()
                .all(|w| w.downcast::<PopoverView>().is_none()));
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
                            s.snapshot.is_some()
                                && s.web_status.running == crate::WITH_PANELS
                                && s.popover_visible,
                            s.measured_popover_height,
                            s.resize_count,
                        )
                    })
                    .unwrap();
                let bounds = |cx: &mut AsyncApp, handle: gpui::AnyWindowHandle| {
                    let rect = platform::window_rect(&native_handle(cx, handle).unwrap()).unwrap();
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
                let pill_bounds = bounds(cx, pill.into());
                let popover = cx
                    .update(|cx| {
                        cx.windows()
                            .into_iter()
                            .find_map(|w| w.downcast::<PopoverView>())
                    })
                    .unwrap()
                    .unwrap();
                let popover = bounds(cx, popover.into());
                let taskbar_ok = exercise_taskbar_order(cx, pill, &store).await;

                // Verify lazy Main Panel open & close-to-hide lifecycle.
                commands.send(HostCommand::OpenMainPanel).unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(260))
                    .await;
                if !crate::WITH_PANELS {
                    let blocked = cx
                        .read_entity(&store, |s, cx| {
                            !s.main_panel_visible
                                && !s.writes_pending()
                                && cx.windows()
                                    .iter()
                                    .all(|w| w.downcast::<MainPanelView>().is_none())
                        })
                        .unwrap();
                    report
                        .send((
                            ready,
                            measured,
                            resizes,
                            pill_bounds,
                            popover,
                            taskbar_ok && blocked,
                            Instant::now(),
                        ))
                        .unwrap();
                    commands.send(HostCommand::Quit).unwrap();
                    return;
                }
                let panel_opened = cx
                    .read_entity(&store, |s, _| s.main_panel_visible && !s.popover_visible)
                    .unwrap();
                let has_popover = |cx: &mut AsyncApp| {
                    cx.update(|cx| {
                        cx.windows()
                            .into_iter()
                            .any(|w| w.downcast::<PopoverView>().is_some())
                    })
                    .unwrap()
                };
                // "Never" must retain the hidden window, even past all finite delays.
                commands.send(HostCommand::ExpireHiddenWindows).unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let retained = has_popover(cx);
                let panel_ok =
                    exercise_panel(cx, &store, &commands, &lock, &panel_config_path).await;
                // The saved delay changes from "never" to zero while quick view is hidden.
                let applied = !has_popover(cx);
                commands
                    .send(HostCommand::TogglePopover {
                        anchor: None,
                        toggle: false,
                        activate: false,
                    })
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let reopened = has_popover(cx);
                commands.send(HostCommand::HidePopover).unwrap();
                commands.send(HostCommand::HideMainPanel).unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let panel_hidden = cx
                    .read_entity(&store, |s, _| !s.main_panel_visible)
                    .unwrap();

                let find_panel = |cx: &mut AsyncApp| {
                    cx.update(|cx| {
                        cx.windows()
                            .into_iter()
                            .find_map(|w| w.downcast::<MainPanelView>())
                    })
                    .unwrap()
                };
                let immediate = reopened && !has_popover(cx);
                let original = find_panel(cx).unwrap();
                commands.send(HostCommand::OpenMainPanel).unwrap();
                commands.send(HostCommand::ExpireHiddenWindows).unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(220))
                    .await;
                let warm = find_panel(cx) == Some(original);
                commands.send(HostCommand::HideMainPanel).unwrap();
                commands.send(HostCommand::ExpireHiddenWindows).unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(220))
                    .await;
                let released = find_panel(cx).is_none();
                commands.send(HostCommand::OpenMainPanel).unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(320))
                    .await;
                let restored = find_panel(cx).is_some_and(|handle| {
                    handle != original
                        && handle
                            .read_with(cx, |view, cx| {
                                view.active_tab == crate::views::panel::PanelTab::Settings
                                    && view.is_draft_dirty(cx)
                                    && !view.draft.desktop.pill_auto_dock
                            })
                            .unwrap_or(false)
                });
                println!("CACHE warm={warm} released={released} restored={restored} retained={retained} applied={applied} immediate={immediate}");
                let panel_ok = panel_ok && warm && released && restored && retained && applied && immediate;
                report
                    .send((
                        ready,
                        measured,
                        resizes,
                        pill_bounds,
                        popover,
                        taskbar_ok && panel_opened && panel_ok && panel_hidden,
                        Instant::now(),
                    ))
                    .unwrap();

                // No preference or WebUI write should be needed to keep this save alive.
                lock.lock().unwrap();
                commands
                    .send(HostCommand::DeletePricingOverride {
                        model_id: "smoke-model".into(),
                    })
                    .unwrap();
                commands.send(HostCommand::Quit).unwrap();
                handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(780)).await;
                    drop(lock);
                });
            })
            .detach();
        });
    let (ready, measured, resizes, pill, popover, panel_lifecycle_ok, quit_at) =
        results.recv().unwrap();
    println!("SMOKE: ready={ready} measured={measured:?} resizes={resizes} pill={pill:?} popover={popover:?} panel_ok={panel_lifecycle_ok} elapsed={:?}", start.elapsed());
    assert!(ready && pill.3 && popover.3 && panel_lifecycle_ok);
    assert!((pill.1 - PILL_WIDTH_QUOTA).abs() <= 1.0 && (pill.2 - PILL_HEIGHT).abs() <= 1.0);
    assert!((popover.1 - POPOVER_WIDTH).abs() <= 1.0);
    assert!(measured.is_some_and(|h| (400.0..=740.0).contains(&h)));
    assert!(resizes <= 2);
    assert_eq!(popover.0.overlap_area(pill.0), 0);
    if !crate::WITH_PANELS {
        rt.shutdown_timeout(Duration::from_millis(350));
        return;
    }
    let (saved, _) = quota_core::load_config(Some(&cfg_path)).unwrap();
    assert_eq!(saved.desktop.theme, "light");
    assert!(!saved.web_server.enabled);
    rt.shutdown_timeout(Duration::from_millis(350));
    assert!(saved.desktop.pill_hover_popover);
    assert_eq!(saved.desktop.pill_mode, "quota-tps");
    assert_eq!(saved.currency, CurrencyMode::Cny);
    assert_eq!(saved.desktop.window_cache.panel_seconds, 15);
    assert_eq!(saved.desktop.window_cache.popover_seconds, 0);
    assert!(!saved.pricing.overrides.contains_key("smoke-model"));
    assert!(quit_at.elapsed() >= Duration::from_millis(780));
    assert!(quit_at.elapsed() < Duration::from_secs(3));
}
