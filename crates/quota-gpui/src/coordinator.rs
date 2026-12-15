#[cfg(test)]
mod tests;
mod windows;

use gpui::{App, AppContext, AsyncApp, Entity};
use quota_core::AppConfig;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::backend::{AppEvent, Backend, PanelRpc, WebRequest};
use crate::platform::{self, ScreenRect};
use crate::state::{HostCommand, Preference, QuotaStore};
use crate::tray::TrayHost;
use crate::views::panel::MainPanelView;
use crate::{log_error, log_info};
use windows::{
    hide_main_panel, hide_popover, native_handle, open_main_panel_window, open_pill_window,
    resize_visible_popover, resolve_popover_anchor, show_main_panel, show_popover,
    sync_main_panel_theme, sync_pill_geometry, visible_pill_rect, WindowCache,
};

const SAVE_TIMEOUT: Duration = Duration::from_secs(3);
const POPOVER_HOVER_OPEN_DELAY: Duration = Duration::from_millis(240);
const POPOVER_HOVER_CLOSE_DELAY: Duration = Duration::from_millis(320);

#[derive(Clone, Copy, Debug, Default)]
enum PopoverAnchorKind {
    #[default]
    Pill,
    Tray(Option<ScreenRect>),
}

#[derive(Default)]
struct HoverState {
    pill_hovered: bool,
    popover_hovered: bool,
    opened_by_hover: bool,
    popover_anchor: PopoverAnchorKind,
    dragging: bool,
    menu_open: bool,
    open_gen: u64,
    close_gen: u64,
    close_pending: bool,
    fullscreen_hidden: bool,
}

impl HoverState {
    fn cancel_close(&mut self) {
        self.close_gen = self.close_gen.wrapping_add(1);
        self.close_pending = false;
    }

    fn cancel_timers(&mut self) {
        self.open_gen = self.open_gen.wrapping_add(1);
        self.cancel_close();
    }
}

enum Next {
    Event(AppEvent),
    Command(HostCommand),
}

async fn next_event(
    events: &mut mpsc::UnboundedReceiver<AppEvent>,
    commands: &mut mpsc::UnboundedReceiver<HostCommand>,
) -> Option<Next> {
    tokio::select! {
        event = events.recv() => event.map(Next::Event),
        command = commands.recv() => command.map(Next::Command),
    }
}

pub fn run(
    cx: &mut App,
    initial_config: AppConfig,
    mut backend: Backend,
    rt_bg: tokio::runtime::Handle,
) -> Entity<QuotaStore> {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let store: Entity<QuotaStore> =
        cx.new(|_| QuotaStore::new(initial_config.clone(), cmd_tx.clone()));

    let mut tray = match TrayHost::install(&initial_config, cmd_tx.clone()) {
        Ok(t) => Some(t),
        Err(err) => {
            log_error(&format!("初始化系统托盘失败: {err:#}"));
            None
        }
    };

    // Only the pill needs a native window at startup.
    let pill_handle =
        open_pill_window(store.clone(), &initial_config, cx).expect("创建原生悬浮胶囊窗口失败");

    let watch_fullscreen =
        |config: &AppConfig| config.desktop.show_pill && config.desktop.pill_hide_fullscreen;
    let (fullscreen_tx, mut fullscreen_rx) =
        tokio::sync::watch::channel(watch_fullscreen(&initial_config));
    // AppKit queries must run on the UI thread.
    let events = backend.event_tx.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut last = false;
        while !events.is_closed() {
            let enabled = *fullscreen_rx.borrow_and_update();
            if !enabled {
                if last {
                    last = false;
                    let _ = events.send(AppEvent::FullscreenChanged(false));
                }
                if fullscreen_rx.changed().await.is_err() {
                    break;
                }
                continue;
            }
            #[cfg(target_os = "macos")]
            let active = platform::is_fullscreen_app_active();
            #[cfg(not(target_os = "macos"))]
            let active = cx
                .background_executor()
                .spawn(async { platform::is_fullscreen_app_active() })
                .await;
            if active != last {
                last = active;
                if events.send(AppEvent::FullscreenChanged(active)).is_err() {
                    break;
                }
            }
            tokio::select! {
                _ = cx.background_executor().timer(Duration::from_secs(2)) => {},
                result = fullscreen_rx.changed() => if result.is_err() { break; },
            }
        }
    })
    .detach();

    let ui_store = store.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut quit_requested: Option<Instant> = None;
        let mut hover = HoverState::default();
        #[cfg(windows)]
        let mut last_order_check = Instant::now();
        let cache = initial_config.desktop.window_cache;
        let mut main_panel = WindowCache::<MainPanelView>::new(cache.panel_seconds);
        main_panel.on_release = Some(MainPanelView::release_caches);
        let mut panel_placement = None;
        let mut quick_view = WindowCache::new(cache.popover_seconds);
        // Release GPUI borrows before native resize callbacks.
        let pill_native = native_handle(cx, pill_handle.into());
        let pill_native = pill_native.as_ref();
        if let Some(native) = pill_native {
            platform::configure_floating_window(native, true);
        }
        #[cfg(windows)]
        let _taskbar_watch = pill_native.and_then(platform::watch_pill);
        sync_pill_geometry(
            cx,
            &pill_handle,
            &store,
            hover.pill_hovered,
            hover.fullscreen_hidden,
        );
        log_info("GPUI windows initialized and placed");
        #[cfg(target_os = "macos")]
        if tray.is_some() && pill_native.is_some_and(platform::pill_is_visible) {
            log_info("macOS tray and pill ready");
        }

        // Full saves must see acknowledged native preferences. Queue conflicting commands
        // in order, keeping drag, browser, and other UI interactions responsive.
        let mut deferred = VecDeque::new();
        let mut saving_full = false;
        let mut moved_during_save = false;
        loop {
            let mut wait_for_preferences = backend.settings.pending
                || cx
                    .read_entity(&store, |s, _| s.web_pending > 0)
                    .unwrap_or(false);
            let can_resume = !saving_full
                && !(wait_for_preferences
                    && matches!(deferred.front(), Some(HostCommand::SaveFullConfig { .. })));
            let next = if can_resume && !deferred.is_empty() {
                Next::Command(deferred.pop_front().unwrap())
            } else {
                let Some(next) = next_event(&mut backend.events, &mut cmd_rx).await else {
                    break;
                };
                if let Next::Command(
                    cmd @ (HostCommand::SaveFullConfig { .. }
                    | HostCommand::SavePricingOverride { .. }
                    | HostCommand::DeletePricingOverride { .. }),
                ) = &next
                {
                    let _ = cx.update_entity(&store, |s, cx| {
                        // Retry once per new submission. Replaying a deferred save must not loop.
                        if matches!(cmd, HostCommand::SaveFullConfig { .. })
                            && s.save_error.is_some()
                            && !saving_full
                            && !wait_for_preferences
                        {
                            backend.settings.save(&s.config);
                            wait_for_preferences = true;
                        }
                        s.config_writes += 1;
                        s.write_error = None;
                        cx.notify();
                    });
                }
                if let Next::Command(
                    cmd @ (HostCommand::ChangePreference(_)
                    | HostCommand::ToggleWebServer
                    | HostCommand::SaveFullConfig { .. }),
                ) = next
                {
                    if saving_full
                        || !deferred.is_empty()
                        || (wait_for_preferences
                            && matches!(cmd, HostCommand::SaveFullConfig { .. }))
                    {
                        deferred.push_back(cmd);
                        continue;
                    }
                    Next::Command(cmd)
                } else {
                    next
                }
            };
            match next {
                Next::Event(AppEvent::Snapshot(snapshot)) => {
                    if let Some(t) = &tray {
                        t.set_tooltip(&snapshot.pill.tooltip_text);
                    }
                    let _ = cx.update_entity(&store, |s, cx| {
                        let enabled_count = |snapshot: &quota_core::watcher::PublishedSnapshots| {
                            snapshot
                                .dashboard
                                .providers
                                .iter()
                                .filter(|p| p.enabled)
                                .count()
                        };
                        if s.snapshot.as_deref().map(enabled_count)
                            != Some(enabled_count(&snapshot))
                        {
                            s.measured_popover_height = None;
                        }
                        let revision = snapshot.dashboard.pricing_revision;
                        if s.pricing_revision.is_some_and(|loaded| loaded < revision)
                            && !s.pricing_loading
                        {
                            s.pricing_loading = true;
                            s.send(HostCommand::LoadEffectivePricing);
                        }
                        s.snapshot = Some(snapshot);
                        s.last_error = None;
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::SettingsSaved { revision, error }) => {
                    if backend.settings.acknowledge(revision) {
                        let _ = cx.update_entity(&store, |s, cx| {
                            s.save_error = error;
                            cx.notify();
                        });
                    }
                }
                Next::Event(AppEvent::WebStatus {
                    status,
                    request,
                    error,
                }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        if !matches!(request, WebRequest::OpenBrowser) {
                            s.web_pending = s.web_pending.saturating_sub(1);
                        }
                        if matches!(request, WebRequest::Toggle) && error.is_none() {
                            s.config.web_server.enabled = status.running;
                            s.config_revision = s.config_revision.wrapping_add(1);
                            backend.settings.save(&s.config);
                        }
                        s.web_status = status;
                        s.web_error = error;
                        if let Some(tray) = &tray {
                            tray.sync_menu(s);
                        }
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::FullConfigSaved { result }) => {
                    saving_full = false;
                    let saved_cache = cx
                        .update_entity(&store, |s, cx| {
                            s.config_writes -= 1;
                            cx.notify();
                            let (mut saved, status, warning) = match result {
                                Ok(saved) => saved,
                                Err(err) => {
                                    s.write_failed(err);
                                    if moved_during_save {
                                        backend.settings.save(&s.config);
                                    }
                                    return None;
                                }
                            };
                            let mut warnings = Vec::new();
                            if let Some(warning) = warning {
                                warnings.push(warning);
                            }
                            let mut repair = moved_during_save;
                            saved.desktop.pill_x = s.config.desktop.pill_x;
                            saved.desktop.pill_y = s.config.desktop.pill_y;
                            if saved.desktop.autostart != s.config.desktop.autostart
                                && saved.desktop.autostart != s.autostart_enabled
                            {
                                match platform::set_autostart_enabled(saved.desktop.autostart) {
                                    Ok(()) => s.autostart_enabled = saved.desktop.autostart,
                                    Err(err) => {
                                        saved.desktop.autostart = s.autostart_enabled;
                                        repair = true;
                                        warnings.push(format!("同步开机自启失败，{err:#}"));
                                    }
                                }
                            }
                            if saved.desktop.global_hotkey != s.config.desktop.global_hotkey {
                                let result = tray
                                    .as_mut()
                                    .ok_or_else(|| anyhow::anyhow!("托盘不可用"))
                                    .and_then(|t| t.sync_hotkey(&saved.desktop.global_hotkey));
                                if let Err(err) = result {
                                    saved
                                        .desktop
                                        .global_hotkey
                                        .clone_from(&s.config.desktop.global_hotkey);
                                    repair = true;
                                    warnings.push(format!("注册热键失败，{err:#}"));
                                }
                            }
                            if saved.currency != s.config.currency {
                                s.currency_override = None;
                            }
                            s.config = *saved;
                            backend
                                .performance
                                .set_enabled(s.config.desktop.performance_logging);
                            fullscreen_tx.send_replace(watch_fullscreen(&s.config));
                            s.web_status = status;
                            s.web_error = None;
                            if repair {
                                backend.settings.save(&s.config);
                            }
                            s.config_revision = s.config_revision.wrapping_add(1);
                            s.last_full_config_save_id = s.last_full_config_save_id.wrapping_add(1);
                            if warnings.is_empty() {
                                s.set_notice("设置已保存并立即生效", false);
                            } else {
                                s.set_notice(format!("设置已保存，{}", warnings.join("。")), true);
                            }
                            if let Some(tray_host) = &tray {
                                tray_host.sync_menu(s);
                            }
                            Some(s.config.desktop.window_cache)
                        })
                        .ok()
                        .flatten();
                    moved_during_save = false;
                    if let Some(cache) = saved_cache {
                        main_panel.set_delay(cx, cache.panel_seconds);
                        quick_view.set_delay(cx, cache.popover_seconds);
                        sync_pill_geometry(
                            cx,
                            &pill_handle,
                            &store,
                            hover.pill_hovered,
                            hover.fullscreen_hidden,
                        );
                        if let Some(panel) = &main_panel.handle {
                            sync_main_panel_theme(cx, panel, &store);
                        }
                    }
                }
                Next::Event(AppEvent::PricingMutationDone { result }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.config_writes -= 1;
                        match result {
                            Ok((pricing, message, warning)) => {
                                s.config.pricing = pricing;
                                s.config_revision = s.config_revision.wrapping_add(1);
                                if let Some(err) = warning {
                                    s.set_notice(format!("{message}，{err}"), true);
                                    s.send(HostCommand::LoadEffectivePricing);
                                } else {
                                    s.set_notice(format!("{message}，已重新估值"), false);
                                }
                            }
                            Err(err) => s.write_failed(err),
                        }
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::EffectivePricingLoaded { rows }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.pricing_loading = false;
                        match rows {
                            Ok((revision, list)) => {
                                if s.snapshot
                                    .as_ref()
                                    .is_some_and(|snap| snap.dashboard.pricing_revision > revision)
                                {
                                    s.pricing_loading = true;
                                    s.send(HostCommand::LoadEffectivePricing);
                                } else if s.pricing_revision.is_none_or(|loaded| revision >= loaded)
                                {
                                    s.effective_pricing = list.into();
                                    s.pricing_revision = Some(revision);
                                    s.pricing_error = None;
                                }
                            }
                            Err(err) => s.pricing_error = Some(err),
                        }
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::SessionRequestsLoaded { request_id, page }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        if s.accept_session_page(request_id, page) {
                            cx.notify();
                        }
                    });
                }
                Next::Event(AppEvent::OfficialPricingPreviewed { report }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.pricing_preview_loading = false;
                        match report {
                            Ok(rep) => {
                                s.pricing_preview = Some(Arc::new(rep));
                                s.pricing_preview_error = None;
                            }
                            Err(err) => {
                                s.pricing_preview_error = Some(err.clone());
                                s.set_notice(format!("检查官方价格失败：{err}"), true);
                            }
                        }
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::OfficialPricingApplied { error }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.pricing_applying = false;
                        if let Some(err) = error {
                            s.write_failed(format!("应用官方价格失败，{err}"));
                        } else {
                            s.pricing_preview = None;
                            s.set_notice("已应用官方最新价格并立即重新计算等效费用", false);
                        }
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::StatuslineSetupDone { result }) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.statusline_busy = false;
                        match result {
                            Ok(msg) => s.set_notice(msg, false),
                            Err(err) => s.write_failed(err),
                        }
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::RefreshDone(error)) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.refreshing = false;
                        s.last_error = error;
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::Error(error)) => {
                    let _ = cx.update_entity(&store, |s, cx| {
                        s.last_error = Some(error);
                        cx.notify();
                    });
                }
                Next::Event(AppEvent::HoverOpenFired(gen_id)) => {
                    if gen_id != hover.open_gen || hover.fullscreen_hidden {
                        continue;
                    }
                    let cursor_still_on_pill = pill_native.is_some_and(platform::cursor_in_window);
                    if !cursor_still_on_pill {
                        hover.pill_hovered = false;
                        let _ = cx.update_entity(&store, |s, cx| {
                            if s.pill_hovered {
                                s.pill_hovered = false;
                                cx.notify();
                            }
                        });
                    } else if hover.pill_hovered && !hover.dragging && !hover.menu_open {
                        let (hover_enabled, already_visible) = cx
                            .read_entity(&store, |s, _| {
                                (s.config.desktop.pill_hover_popover, s.popover_visible)
                            })
                            .unwrap_or((false, false));
                        if hover_enabled && !already_visible {
                            hover.popover_anchor = PopoverAnchorKind::Pill;
                            let pill_rect =
                                visible_pill_rect(cx, &store, pill_native, hover.fullscreen_hidden);
                            show_popover(cx, &mut quick_view, &store, pill_rect, pill_rect, false);
                            hover.opened_by_hover = true;
                        }
                    }
                }

                Next::Event(AppEvent::HoverCloseFired(gen_id)) => {
                    if gen_id == hover.close_gen && hover.close_pending {
                        hover.close_pending = false;
                        let on_pill = pill_native.is_some_and(platform::cursor_in_window);
                        let on_popover = quick_view
                            .native_handle(cx)
                            .as_ref()
                            .is_some_and(platform::cursor_in_window);
                        if hover.opened_by_hover && !on_pill && !on_popover {
                            hover.pill_hovered = false;
                            hover.popover_hovered = false;
                            hover.opened_by_hover = false;
                            let _ = cx.update_entity(&store, |s, _| s.pill_hovered = false);
                            hide_popover(cx, &mut quick_view, &store);
                            sync_pill_geometry(
                                cx,
                                &pill_handle,
                                &store,
                                false,
                                hover.fullscreen_hidden,
                            );
                        }
                    }
                }
                Next::Event(AppEvent::CountdownTick) => {
                    let now = Instant::now();
                    main_panel.release_if_idle(cx, now);
                    quick_view.release_if_idle(cx, now);
                    // A missed mouse exit needs the same grace period as a normal exit.
                    if hover.opened_by_hover
                        && !hover.close_pending
                        && !pill_native.is_some_and(platform::cursor_in_window)
                        && !quick_view
                            .native_handle(cx)
                            .as_ref()
                            .is_some_and(platform::cursor_in_window)
                    {
                        schedule_hover_close(&rt_bg, &mut hover, &backend.event_tx);
                    }
                    let (pill, popover, panel) = cx
                        .read_entity(&store, |s, _| {
                            (
                                s.config.desktop.show_pill && !hover.fullscreen_hidden,
                                s.popover_visible,
                                s.main_panel_visible,
                            )
                        })
                        .unwrap_or_default();
                    if pill {
                        // Auto-hide and Explorer restarts can change Z order without a focus change.
                        #[cfg(windows)]
                        if let Some(native) = pill_native
                            && now.duration_since(last_order_check) >= Duration::from_secs(10)
                        {
                            last_order_check = now;
                            platform::restore_pill_order(native);
                        }
                        let _ = pill_handle
                            .update(cx, |view, window, cx| view.refresh_clock(window, cx));
                    }
                    if popover && let Some(handle) = quick_view.handle {
                        let _ = handle.update(cx, |_, _, cx| cx.notify());
                    }
                    if panel && let Some(handle) = &main_panel.handle {
                        let _ = handle.update(cx, |view, _, cx| {
                            if view.active_tab == crate::views::panel::PanelTab::Overview {
                                cx.notify();
                            }
                        });
                    }
                }
                Next::Event(AppEvent::FullscreenChanged(fs_active)) => {
                    let hide_on_fs = cx
                        .read_entity(&store, |s, _| watch_fullscreen(&s.config))
                        .unwrap_or(false);
                    let next_hidden = hide_on_fs && fs_active;
                    if next_hidden != hover.fullscreen_hidden {
                        hover.fullscreen_hidden = next_hidden;
                        if next_hidden {
                            hover.cancel_timers();
                            hover.pill_hovered = false;
                            let _ = cx.update_entity(&store, |s, _| s.pill_hovered = false);
                            if hover.opened_by_hover {
                                hover.opened_by_hover = false;
                                hide_popover(cx, &mut quick_view, &store);
                            }
                        }
                        sync_pill_geometry(
                            cx,
                            &pill_handle,
                            &store,
                            hover.pill_hovered,
                            hover.fullscreen_hidden,
                        );
                    }
                }
                Next::Command(cmd) => match cmd {
                    HostCommand::TogglePopover {
                        anchor,
                        toggle,
                        activate,
                    } => {
                        hover.cancel_timers();
                        let currently_visible = cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false);
                        if currently_visible && toggle && !hover.opened_by_hover {
                            hide_popover(cx, &mut quick_view, &store);
                            hover.opened_by_hover = false;
                        } else {
                            let anchor_kind = match anchor {
                                Some(rect) => PopoverAnchorKind::Tray(Some(rect)),
                                None => PopoverAnchorKind::Pill,
                            };
                            hover.popover_anchor = anchor_kind;
                            let pill_rect =
                                visible_pill_rect(cx, &store, pill_native, hover.fullscreen_hidden);
                            let effective_anchor = resolve_popover_anchor(anchor_kind, pill_rect);
                            show_popover(
                                cx,
                                &mut quick_view,
                                &store,
                                effective_anchor,
                                pill_rect,
                                activate,
                            );
                            hover.opened_by_hover = false;
                        }
                    }
                    HostCommand::FocusPopover => {
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        if let Some(ref native) = quick_view.native_handle(cx) {
                            platform::focus_window(native);
                        }
                    }
                    HostCommand::HidePopover => {
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        hide_popover(cx, &mut quick_view, &store);
                    }
                    #[cfg(test)]
                    HostCommand::ExpireHiddenWindows => {
                        let after_timeout = Instant::now() + Duration::from_secs(3600);
                        quick_view.release_if_idle(cx, after_timeout);
                        main_panel.release_if_idle(cx, after_timeout);
                    }
                    HostCommand::OpenMainPanel
                    | HostCommand::HideMainPanel
                    | HostCommand::ToggleWebServer
                    | HostCommand::OpenWebUi
                        if !crate::WITH_PANELS =>
                    {
                        continue
                    }
                    HostCommand::OpenMainPanel => {
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        if cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false)
                        {
                            hide_popover(cx, &mut quick_view, &store);
                        }
                        let creating = main_panel.handle.is_none();
                        if creating {
                            match open_main_panel_window(
                                cx,
                                store.clone(),
                                &mut main_panel,
                                panel_placement,
                            ) {
                                Ok(handle) => {
                                    main_panel.handle = Some(handle);
                                }
                                Err(err) => {
                                    log_error(&format!("创建原生主面板窗口失败: {err:#}"));
                                    let _ = cx.update_entity(&store, |s, cx| {
                                        s.last_error = Some(format!("打开主面板失败: {err:#}"));
                                        cx.notify();
                                    });
                                    continue;
                                }
                            }
                        }
                        main_panel.shown();
                        if let Some(panel) = &main_panel.handle {
                            show_main_panel(
                                cx,
                                panel,
                                &store,
                                if creating {
                                    panel_placement.take()
                                } else {
                                    None
                                },
                            );
                        }
                    }
                    HostCommand::HideMainPanel => {
                        if let Some(panel) = main_panel.handle
                            && cx
                                .read_entity(&store, |s, _| s.main_panel_visible)
                                .unwrap_or(false)
                        {
                            panel_placement = native_handle(cx, panel.into())
                                .as_ref()
                                .and_then(platform::main_placement);
                            hide_main_panel(cx, &panel, &store);
                            main_panel.hidden(cx);
                        }
                    }
                    HostCommand::ResizePopover(height) => {
                        let popover_visible = cx
                            .update_entity(&store, |s, _| {
                                #[cfg(test)]
                                {
                                    s.resize_count += 1;
                                }
                                s.measured_popover_height = Some(height);
                                s.popover_visible
                            })
                            .unwrap_or(false);
                        if popover_visible && let Some(handle) = &quick_view.handle {
                            let pill_rect =
                                visible_pill_rect(cx, &store, pill_native, hover.fullscreen_hidden);
                            let effective_anchor =
                                resolve_popover_anchor(hover.popover_anchor, pill_rect);
                            resize_visible_popover(cx, handle, &store, effective_anchor, pill_rect);
                        }
                    }
                    HostCommand::SetPillHovered(is_hovered) => {
                        if hover.dragging || hover.menu_open {
                            continue;
                        }
                        let actual_hovered = pill_native.is_some_and(platform::cursor_in_window);
                        if is_hovered != actual_hovered {
                            // Ignore stale hover events queued during modal drag/menu loops.
                            continue;
                        }
                        hover.pill_hovered = is_hovered;
                        let (hover_enabled, popover_visible) = cx
                            .update_entity(&store, |s, cx| {
                                s.pill_hovered = is_hovered;
                                cx.notify();
                                (s.config.desktop.pill_hover_popover, s.popover_visible)
                            })
                            .unwrap_or((false, false));

                        sync_pill_geometry(
                            cx,
                            &pill_handle,
                            &store,
                            hover.pill_hovered,
                            hover.fullscreen_hidden,
                        );

                        if is_hovered {
                            hover.cancel_close();
                            if hover_enabled && !popover_visible {
                                schedule_hover_open(&rt_bg, &mut hover, &backend.event_tx);
                            }
                        } else {
                            hover.open_gen = hover.open_gen.wrapping_add(1);
                            if hover.opened_by_hover && !hover.popover_hovered {
                                schedule_hover_close(&rt_bg, &mut hover, &backend.event_tx);
                            }
                        }
                    }
                    HostCommand::SetPopoverHovered(is_hovered) => {
                        let popover_visible = cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false);
                        let actual_hovered = popover_visible
                            && quick_view
                                .native_handle(cx)
                                .as_ref()
                                .is_some_and(platform::cursor_in_window);
                        if is_hovered != actual_hovered {
                            continue;
                        }
                        hover.popover_hovered = is_hovered;
                        if is_hovered {
                            hover.cancel_close();
                        } else if hover.opened_by_hover && !hover.pill_hovered {
                            schedule_hover_close(&rt_bg, &mut hover, &backend.event_tx);
                        }
                    }
                    HostCommand::StartPillDrag => {
                        let Some(native) = pill_native else { continue };
                        hover.dragging = true;
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        // Dismiss any visible popover immediately before starting drag.
                        if cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false)
                        {
                            hide_popover(cx, &mut quick_view, &store);
                        }
                        platform::drag_pill(native, cx).await;
                        hover.dragging = false;
                        let initial_hovered = platform::cursor_in_window(native);
                        hover.pill_hovered = initial_hovered;
                        if let Some(rect) = platform::window_rect(native) {
                            let _ = cx.update_entity(&store, |s, cx| {
                                s.pill_hovered = initial_hovered;
                                s.config.desktop.pill_x = Some(rect.x);
                                s.config.desktop.pill_y = Some(rect.y);
                                if saving_full {
                                    moved_during_save = true;
                                } else {
                                    backend.settings.save(&s.config);
                                }
                                cx.notify();
                            });

                            sync_pill_geometry(
                                cx,
                                &pill_handle,
                                &store,
                                hover.pill_hovered,
                                hover.fullscreen_hidden,
                            );
                        }
                        // Re-sync GPUI hover + TME_LEAVE after modal drag & edge snapping so
                        // leaving the pill later fires WM_MOUSELEAVE reliably.
                        let still_hovered = platform::sync_cursor_hover(native);
                        hover.pill_hovered = still_hovered;
                        let hover_enabled = cx
                            .update_entity(&store, |s, cx| {
                                if s.pill_hovered != still_hovered {
                                    s.pill_hovered = still_hovered;
                                    cx.notify();
                                }
                                s.config.desktop.pill_hover_popover
                            })
                            .unwrap_or(false);
                        // If the cursor remains over the pill in hover auto-open mode,
                        // re-open the popover next to the pill's new position automatically.
                        if still_hovered
                            && hover_enabled
                            && !hover.menu_open
                            && !hover.fullscreen_hidden
                        {
                            schedule_hover_open(&rt_bg, &mut hover, &backend.event_tx);
                        }
                    }
                    HostCommand::ShowPillMenu => {
                        let Some(native) = pill_native else { continue };
                        hover.menu_open = true;
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        if cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false)
                        {
                            hide_popover(cx, &mut quick_view, &store);
                        }
                        if let Some(t) = &tray {
                            t.popup_pill_menu(native);
                        }
                        hover.menu_open = false;
                        let still_hovered = platform::sync_cursor_hover(native);
                        hover.pill_hovered = still_hovered;
                        let _ = cx.update_entity(&store, |s, cx| {
                            if s.pill_hovered != still_hovered {
                                s.pill_hovered = still_hovered;
                                cx.notify();
                            }
                        });
                    }
                    HostCommand::ForceRefresh => {
                        let already = cx
                            .update_entity(&store, |s, cx| {
                                if s.refreshing {
                                    true
                                } else {
                                    s.refreshing = true;
                                    cx.notify();
                                    false
                                }
                            })
                            .unwrap_or(true);
                        if !already {
                            let _ = backend.refresh.send(());
                        }
                    }

                    HostCommand::ChangePreference(preference) => {
                        let mut hide_preview = false;
                        let _ = cx.update_entity(&store, |s, cx| {
                            let desktop = &mut s.config.desktop;
                            match preference {
                                Preference::CycleTheme => {
                                    desktop.theme =
                                        match desktop.theme.trim().to_ascii_lowercase().as_str() {
                                            "dark" => "light",
                                            "light" => "system",
                                            _ => "dark",
                                        }
                                        .to_owned();
                                }
                                Preference::ToggleShowPill => {
                                    desktop.show_pill = !desktop.show_pill;
                                    fullscreen_tx.send_replace(
                                        desktop.show_pill && desktop.pill_hide_fullscreen,
                                    );
                                    if !desktop.show_pill {
                                        hover.pill_hovered = false;
                                        s.pill_hovered = false;
                                        hide_preview = true;
                                    }
                                }
                                Preference::TogglePillMode => {
                                    desktop.pill_mode = if desktop.pill_mode == "quota-tps" {
                                        "quota"
                                    } else {
                                        "quota-tps"
                                    }
                                    .to_owned();
                                }
                                Preference::TogglePillHoverPopover => {
                                    desktop.pill_hover_popover = !desktop.pill_hover_popover;
                                    hide_preview = !desktop.pill_hover_popover;
                                }
                                Preference::TogglePerformanceLogging => {
                                    desktop.performance_logging = !desktop.performance_logging;
                                    backend.performance.set_enabled(desktop.performance_logging);
                                }
                                Preference::ToggleAutostart => {
                                    let next = !s.autostart_enabled;
                                    match platform::set_autostart_enabled(next) {
                                        Ok(()) => {
                                            s.autostart_enabled = next;
                                            desktop.autostart = next;
                                        }
                                        Err(err) => {
                                            s.last_error =
                                                Some(format!("切换开机自启失败: {err:#}"));
                                        }
                                    }
                                }
                            }
                            s.config_revision = s.config_revision.wrapping_add(1);
                            backend.settings.save(&s.config);
                            if let Some(tray) = &tray {
                                tray.sync_menu(s);
                            }
                            cx.notify();
                        });
                        if matches!(preference, Preference::CycleTheme)
                            && let Some(panel) = &main_panel.handle
                        {
                            sync_main_panel_theme(cx, panel, &store);
                        }
                        if hide_preview {
                            hover.cancel_timers();
                            if hover.opened_by_hover {
                                hover.opened_by_hover = false;
                                hide_popover(cx, &mut quick_view, &store);
                            }
                        }
                        if matches!(
                            preference,
                            Preference::ToggleShowPill | Preference::TogglePillMode
                        ) {
                            sync_pill_geometry(
                                cx,
                                &pill_handle,
                                &store,
                                hover.pill_hovered,
                                hover.fullscreen_hidden,
                            );
                        }
                    }
                    HostCommand::ToggleWebServer => {
                        let _ = cx.update_entity(&store, |s, cx| {
                            if backend.web.send(WebRequest::Toggle).is_ok() {
                                s.web_pending += 1;
                            } else {
                                s.web_error = Some("WebUI 后台任务已停止".to_owned());
                            }
                            if let Some(tray) = &tray {
                                tray.sync_menu(s);
                            }
                            cx.notify();
                        });
                    }
                    HostCommand::OpenWebUi => {
                        if cx
                            .read_entity(&store, |s, _| s.web_pending == 0 && s.web_status.running)
                            .unwrap_or(false)
                        {
                            let _ = backend.web.send(WebRequest::OpenBrowser);
                        }
                    }
                    HostCommand::OpenExternalUrl(url) => {
                        let _ = backend.rpc.send(PanelRpc::OpenExternalUrl(url));
                    }
                    HostCommand::SaveFullConfig { base, edited } => {
                        saving_full = true;
                        // The hub still has the old preferences if the preceding write failed.
                        let preferences_failed = cx
                            .read_entity(&store, |s, _| s.save_error.is_some())
                            .unwrap_or(true);
                        let error = if preferences_failed {
                            Some("胶囊或 WebUI 偏好未写入，已保留面板草稿，请重新保存")
                        } else if backend
                            .rpc
                            .send(PanelRpc::SaveFullConfig { base, edited })
                            .is_err()
                        {
                            Some("设置保存任务已停止")
                        } else {
                            None
                        };
                        if let Some(error) = error {
                            let _ = backend.event_tx.send(AppEvent::FullConfigSaved {
                                result: Err(error.into()),
                            });
                        }
                    }
                    HostCommand::SavePricingOverride {
                        model_id,
                        override_price,
                    } => {
                        if backend
                            .rpc
                            .send(PanelRpc::SavePricingOverride {
                                model_id,
                                override_price,
                            })
                            .is_err()
                        {
                            let _ = backend.event_tx.send(AppEvent::PricingMutationDone {
                                result: Err("价格保存任务已停止".into()),
                            });
                        }
                    }
                    HostCommand::DeletePricingOverride { model_id } => {
                        if backend
                            .rpc
                            .send(PanelRpc::DeletePricingOverride { model_id })
                            .is_err()
                        {
                            let _ = backend.event_tx.send(AppEvent::PricingMutationDone {
                                result: Err("价格删除任务已停止".into()),
                            });
                        }
                    }
                    HostCommand::LoadEffectivePricing => {
                        let _ = cx.update_entity(&store, |s, cx| {
                            s.pricing_loading = true;
                            cx.notify();
                        });
                        let _ = backend.rpc.send(PanelRpc::LoadEffectivePricing);
                    }
                    HostCommand::LoadSessionRequests { request_id, query } => {
                        let _ = backend
                            .rpc
                            .send(PanelRpc::LoadSessionRequests { request_id, query });
                    }
                    HostCommand::PreviewOfficialPricing => {
                        let _ = cx.update_entity(&store, |s, cx| {
                            s.pricing_preview_loading = true;
                            s.pricing_preview_error = None;
                            cx.notify();
                        });
                        let _ = backend.rpc.send(PanelRpc::PreviewOfficialPricing);
                    }
                    HostCommand::ApplyOfficialPricing {
                        proposed_toml,
                        file_version,
                    } => {
                        let _ = cx.update_entity(&store, |s, cx| {
                            if s.pricing_applying {
                                return;
                            }
                            if backend
                                .rpc
                                .send(PanelRpc::ApplyOfficialPricing {
                                    proposed_toml,
                                    file_version,
                                })
                                .is_ok()
                            {
                                s.pricing_applying = true;
                                s.write_error = None;
                            } else {
                                s.write_failed("官方价格更新任务已停止".into());
                            }
                            cx.notify();
                        });
                    }
                    HostCommand::SetupAgyStatusline { uninstall } => {
                        let _ = cx.update_entity(&store, |s, cx| {
                            if s.statusline_busy {
                                return;
                            }
                            if backend
                                .rpc
                                .send(PanelRpc::SetupAgyStatusline { uninstall })
                                .is_ok()
                            {
                                s.statusline_busy = true;
                                s.write_error = None;
                            } else {
                                s.write_failed("状态栏配置任务已停止".into());
                            }
                            cx.notify();
                        });
                    }
                    HostCommand::Quit => {
                        if quit_requested.is_none() {
                            quit_requested = Some(Instant::now());
                            let _ = cx.read_entity(&store, |s, _| {
                                if s.save_error.is_some()
                                    && !backend.settings.pending
                                    && !saving_full
                                {
                                    backend.settings.save(&s.config);
                                }
                            });
                        }
                    }
                },
            }
            if let Some(start) = quit_requested {
                let (pending, error) = cx
                    .read_entity(&store, |s, _| {
                        (
                            s.writes_pending(),
                            s.save_error.clone().or_else(|| s.write_error.clone()),
                        )
                    })
                    .unwrap_or_default();
                match quit_decision(
                    start.elapsed(),
                    pending || !deferred.is_empty() || backend.settings.pending,
                    error.as_deref(),
                ) {
                    QuitDecision::Wait => continue,
                    QuitDecision::Confirm(reason) if !platform::confirm_unsaved_exit(reason) => {
                        quit_requested = None;
                        continue;
                    }
                    _ => {}
                }
                if let Some(panel) = &main_panel.handle
                    && let Some(ref native) = native_handle(cx, (*panel).into())
                {
                    platform::hide_main_window(native);
                }
                if let Some(ref native) = quick_view.native_handle(cx) {
                    platform::set_window_visible(native, false, false);
                }
                if let Some(native) = pill_native {
                    platform::set_window_visible(native, false, false);
                }
                drop(tray);
                backend.performance.shutdown().await;
                let _ = cx.update(|cx| cx.quit());
                return;
            }
        }
    })
    .detach();
    ui_store
}

#[derive(Debug, PartialEq)]
enum QuitDecision<'a> {
    Wait,
    Confirm(&'a str),
    Exit,
}

fn quit_decision(elapsed: Duration, pending: bool, error: Option<&str>) -> QuitDecision<'_> {
    if pending && elapsed < SAVE_TIMEOUT {
        QuitDecision::Wait
    } else if pending {
        QuitDecision::Confirm("等待保存设置超时。")
    } else if let Some(reason) = error {
        QuitDecision::Confirm(reason)
    } else {
        QuitDecision::Exit
    }
}

fn schedule_hover_open(
    rt_bg: &tokio::runtime::Handle,
    hover: &mut HoverState,
    event_tx: &mpsc::UnboundedSender<AppEvent>,
) {
    hover.open_gen = hover.open_gen.wrapping_add(1);
    let gen_id = hover.open_gen;
    let tx = event_tx.clone();
    rt_bg.spawn(async move {
        tokio::time::sleep(POPOVER_HOVER_OPEN_DELAY).await;
        let _ = tx.send(AppEvent::HoverOpenFired(gen_id));
    });
}

fn schedule_hover_close(
    rt_bg: &tokio::runtime::Handle,
    hover: &mut HoverState,
    event_tx: &mpsc::UnboundedSender<AppEvent>,
) {
    if hover.close_pending {
        return;
    }
    hover.close_gen = hover.close_gen.wrapping_add(1);
    hover.close_pending = true;
    let gen_id = hover.close_gen;
    let tx = event_tx.clone();
    rt_bg.spawn(async move {
        tokio::time::sleep(POPOVER_HOVER_CLOSE_DELAY).await;
        let _ = tx.send(AppEvent::HoverCloseFired(gen_id));
    });
}
