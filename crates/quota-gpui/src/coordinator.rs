#[cfg(test)]
mod tests;
mod windows;

use gpui::{App, AppContext, AsyncApp, Entity};
use quota_core::AppConfig;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::backend::{AppEvent, Backend, WebRequest};
use crate::state::{HostCommand, Preference, QuotaStore};
use crate::tray::TrayHost;
use crate::win32::{self, ScreenRect, POPOVER_DEFAULT_HEIGHT, POPOVER_WIDTH};
use crate::{log_error, log_info};
use windows::{
    hide_popover, open_pill_window, open_popover_window, resize_visible_popover,
    resolve_popover_anchor, show_popover, sync_pill_geometry, visible_pill_rect, window_hwnd,
    window_scale,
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

    let tray = match TrayHost::install(&initial_config, cmd_tx.clone()) {
        Ok(t) => Some(t),
        Err(err) => {
            log_error(&format!("初始化系统托盘失败: {err:#}"));
            None
        }
    };

    // Create both windows hidden inside `app.run` (while `AppCell` is mutably borrowed).
    // All Win32 SetWindowPos / ShowWindow calls happen in the coordinator task outside any
    // `AppCell` borrow so GPUI's synchronous WM_SIZE / WM_MOVE handlers always succeed.
    let pill_handle =
        open_pill_window(store.clone(), &initial_config, cx).expect("创建原生悬浮胶囊窗口失败");
    let popover_handle = open_popover_window(store.clone(), cx).expect("创建原生快查弹窗窗口失败");

    let ui_store = store.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut quit_requested: Option<Instant> = None;
        let mut hover = HoverState::default();
        // Release GPUI borrows before synchronous Win32 resize messages.
        let pill_hwnd = window_hwnd(cx, pill_handle.into());
        let popover_hwnd = window_hwnd(cx, popover_handle.into());
        if let Some(hwnd) = pill_hwnd {
            win32::configure_floating_window(hwnd, true);
        }
        if let Some(hwnd) = popover_hwnd {
            win32::configure_floating_window(hwnd, false);
            win32::apply_rounded_corners(hwnd);
            let scale = window_scale(cx, popover_handle.into());
            let (_screen, work) = win32::monitor_bounds_for_window(Some(hwnd), None);
            let init_rect = win32::place_popover(
                work,
                None,
                None,
                scale,
                POPOVER_WIDTH,
                POPOVER_DEFAULT_HEIGHT,
            );
            win32::set_window_rect(hwnd, init_rect, Some(false), false);
        }
        sync_pill_geometry(
            cx,
            &pill_handle,
            &store,
            hover.pill_hovered,
            hover.fullscreen_hidden,
        );
        log_info("GPUI windows initialized and placed");

        while let Some(next) = next_event(&mut backend.events, &mut cmd_rx).await {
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
                            s.web_pending -= 1;
                        }
                        if matches!(request, WebRequest::Toggle) && error.is_none() {
                            s.config.web_server.enabled = status.running;
                            backend.settings.save(&s.config);
                        }
                        s.web_status = status;
                        s.last_error = error;
                        if let Some(tray) = &tray {
                            tray.sync_menu(s);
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
                    let cursor_still_on_pill = pill_hwnd.is_some_and(win32::cursor_in_window);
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
                                visible_pill_rect(cx, &store, pill_hwnd, hover.fullscreen_hidden);
                            show_popover(cx, &popover_handle, &store, pill_rect, pill_rect, false);
                            hover.opened_by_hover = true;
                        }
                    }
                }

                Next::Event(AppEvent::HoverCloseFired(gen_id)) => {
                    if gen_id == hover.close_gen && hover.close_pending {
                        hover.close_pending = false;
                        let on_pill = pill_hwnd.is_some_and(win32::cursor_in_window);
                        let on_popover = popover_hwnd.is_some_and(win32::cursor_in_window);
                        if hover.opened_by_hover && !on_pill && !on_popover {
                            hover.pill_hovered = false;
                            hover.popover_hovered = false;
                            hover.opened_by_hover = false;
                            let _ = cx.update_entity(&store, |s, _| s.pill_hovered = false);
                            hide_popover(cx, &popover_handle, &store);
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
                    // A missing WM_MOUSELEAVE needs the same grace period as a normal exit.
                    if hover.opened_by_hover
                        && !hover.close_pending
                        && !pill_hwnd.is_some_and(win32::cursor_in_window)
                        && !popover_hwnd.is_some_and(win32::cursor_in_window)
                    {
                        schedule_hover_close(&rt_bg, &mut hover, &backend.event_tx);
                    }
                    let should_tick = cx
                        .read_entity(&store, |s, _| {
                            s.popover_visible
                                || (s.config.desktop.show_pill && !hover.fullscreen_hidden)
                        })
                        .unwrap_or(false);
                    if should_tick {
                        let _ = cx.update_entity(&store, |_, cx| cx.notify());
                    }
                }
                Next::Event(AppEvent::FullscreenChanged(fs_active)) => {
                    let hide_on_fs = cx
                        .read_entity(&store, |s, _| s.config.desktop.pill_hide_fullscreen)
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
                                hide_popover(cx, &popover_handle, &store);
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
                            hide_popover(cx, &popover_handle, &store);
                            hover.opened_by_hover = false;
                        } else {
                            let anchor_kind = match anchor {
                                Some(rect) => PopoverAnchorKind::Tray(Some(rect)),
                                None => PopoverAnchorKind::Pill,
                            };
                            hover.popover_anchor = anchor_kind;
                            let pill_rect =
                                visible_pill_rect(cx, &store, pill_hwnd, hover.fullscreen_hidden);
                            let effective_anchor = resolve_popover_anchor(anchor_kind, pill_rect);
                            show_popover(
                                cx,
                                &popover_handle,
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
                        if let Some(hwnd) = popover_hwnd {
                            win32::focus_window(hwnd);
                        }
                    }
                    HostCommand::HidePopover => {
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        hide_popover(cx, &popover_handle, &store);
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
                        if popover_visible {
                            let pill_rect =
                                visible_pill_rect(cx, &store, pill_hwnd, hover.fullscreen_hidden);
                            let effective_anchor =
                                resolve_popover_anchor(hover.popover_anchor, pill_rect);
                            resize_visible_popover(
                                cx,
                                &popover_handle,
                                &store,
                                effective_anchor,
                                pill_rect,
                            );
                        }
                    }
                    HostCommand::SetPillHovered(is_hovered) => {
                        if hover.dragging || hover.menu_open {
                            continue;
                        }
                        let actual_hovered = pill_hwnd.is_some_and(win32::cursor_in_window);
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
                        let actual_hovered =
                            popover_visible && popover_hwnd.is_some_and(win32::cursor_in_window);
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
                    HostCommand::StartPillDrag { hwnd } => {
                        hover.dragging = true;
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        // Dismiss any visible popover immediately before starting drag.
                        if cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false)
                        {
                            hide_popover(cx, &popover_handle, &store);
                        }
                        win32::start_native_drag(hwnd);
                        hover.dragging = false;
                        let initial_hovered = win32::cursor_in_window(hwnd);
                        hover.pill_hovered = initial_hovered;
                        if let Some(rect) = win32::window_rect(hwnd) {
                            let _ = cx.update_entity(&store, |s, cx| {
                                s.pill_hovered = initial_hovered;
                                s.config.desktop.pill_x = Some(rect.x);
                                s.config.desktop.pill_y = Some(rect.y);
                                backend.settings.save(&s.config);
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
                        let still_hovered = win32::sync_cursor_hover(hwnd);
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
                    HostCommand::ShowPillMenu { hwnd } => {
                        hover.menu_open = true;
                        hover.cancel_timers();
                        hover.opened_by_hover = false;
                        hover.popover_hovered = false;
                        if cx
                            .read_entity(&store, |s, _| s.popover_visible)
                            .unwrap_or(false)
                        {
                            hide_popover(cx, &popover_handle, &store);
                        }
                        // Use popover_hwnd (non-WS_EX_NOACTIVATE) as the TrackPopupMenu owner
                        // so SetForegroundWindow succeeds and clicking outside dismisses cleanly.
                        let menu_owner = popover_hwnd.unwrap_or(hwnd);
                        if let Some(t) = &tray {
                            t.popup_context_menu_for_hwnd(menu_owner);
                        }
                        hover.menu_open = false;
                        let still_hovered = win32::sync_cursor_hover(hwnd);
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
                            }
                            backend.settings.save(&s.config);
                            if let Some(tray) = &tray {
                                tray.sync_menu(s);
                            }
                            cx.notify();
                        });
                        if hide_preview {
                            hover.cancel_timers();
                            if hover.opened_by_hover {
                                hover.opened_by_hover = false;
                                hide_popover(cx, &popover_handle, &store);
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
                                s.last_error = Some("WebUI 后台任务已停止".to_owned());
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
                    HostCommand::Quit => {
                        if quit_requested.is_none() {
                            quit_requested = Some(Instant::now());
                            let _ = cx.read_entity(&store, |s, _| {
                                if s.save_error.is_some() && !backend.settings.pending {
                                    backend.settings.save(&s.config);
                                }
                            });
                        }
                    }
                },
            }
            if let Some(start) = quit_requested {
                // Keep the GPUI loop responsive until the WebUI worker and the newest
                // settings write have both replied. The countdown wakes us on timeout.
                let (web_pending, error) = cx
                    .read_entity(&store, |s, _| (s.web_pending > 0, s.save_error.clone()))
                    .unwrap_or_default();
                match quit_decision(
                    start.elapsed(),
                    web_pending || backend.settings.pending,
                    error.as_deref(),
                ) {
                    QuitDecision::Wait => continue,
                    QuitDecision::Confirm(reason) if !win32::confirm_unsaved_exit(reason) => {
                        quit_requested = None;
                        continue;
                    }
                    _ => {}
                }
                if let Some(hwnd) = popover_hwnd {
                    win32::set_window_visible(hwnd, false, false);
                }
                if let Some(hwnd) = pill_hwnd {
                    win32::set_window_visible(hwnd, false, false);
                }
                drop(tray);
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
