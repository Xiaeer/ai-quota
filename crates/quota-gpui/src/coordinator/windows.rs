use super::PopoverAnchorKind;
use crate::assets::APP_ICON_PNG;
use crate::state::{HostCommand, QuotaStore};
use crate::theme::ResolvedTheme;
use crate::views::panel::MainPanelView;
use crate::views::pill::PillView;
use crate::views::popover::PopoverView;
use crate::win32::{
    self, ScreenRect, MAIN_PANEL_DEFAULT_HEIGHT, MAIN_PANEL_DEFAULT_WIDTH, MAIN_PANEL_MIN_HEIGHT,
    MAIN_PANEL_MIN_WIDTH, PILL_HEIGHT, PILL_WIDTH_QUOTA, PILL_WIDTH_TPS, POPOVER_DEFAULT_HEIGHT,
    POPOVER_WIDTH,
};
use gpui::{
    point, px, size, App, AppContext, AsyncApp, Bounds, Entity, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};
use quota_core::AppConfig;
use std::time::{Duration, Instant};

/// Retain the view (including drafts and scroll handles) independently of the
/// native window. Record when it was hidden so changing a delay applies to
/// time already spent hidden, even when switching away from "never".
pub(super) struct WindowCache<V: gpui::Render + 'static> {
    pub handle: Option<WindowHandle<V>>,
    view: Option<Entity<V>>,
    hidden_since: Option<Instant>,
    lifetime: Option<Duration>,
}

impl<V: gpui::Render + 'static> WindowCache<V> {
    pub fn new(seconds: i32) -> Self {
        Self {
            handle: None,
            view: None,
            hidden_since: None,
            lifetime: Self::lifetime(seconds),
        }
    }

    pub fn hwnd(&self, cx: &mut AsyncApp) -> Option<isize> {
        self.handle
            .and_then(|handle| window_hwnd(cx, handle.into()))
    }

    fn lifetime(seconds: i32) -> Option<Duration> {
        u64::try_from(seconds).ok().map(Duration::from_secs)
    }

    pub fn set_delay(&mut self, cx: &mut AsyncApp, seconds: i32) {
        self.lifetime = Self::lifetime(seconds);
        self.release_if_idle(cx, Instant::now());
    }

    pub fn shown(&mut self) {
        self.hidden_since = None;
    }

    pub fn hidden(&mut self, cx: &mut AsyncApp) {
        if self.handle.is_some() {
            let now = Instant::now();
            self.hidden_since.get_or_insert(now);
            self.release_if_idle(cx, now);
        }
    }

    pub fn release_if_idle(&mut self, cx: &mut AsyncApp, now: Instant) {
        let (Some(hidden), Some(lifetime)) = (self.hidden_since, self.lifetime) else {
            return;
        };
        if now.saturating_duration_since(hidden) < lifetime {
            return;
        }
        self.hidden_since = None;
        if let Some(handle) = self.handle.take() {
            self.view = handle
                .update(cx, |_, window, cx| {
                    window.remove_window();
                    cx.entity()
                })
                .ok();
        }
    }
}

pub(super) fn open_pill_window(
    store: Entity<QuotaStore>,
    config: &AppConfig,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<PillView>> {
    let logical_w = if config.desktop.pill_mode == "quota-tps" {
        PILL_WIDTH_TPS
    } else {
        PILL_WIDTH_QUOTA
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(100.0), px(100.0)),
            size: size(px(logical_w), px(PILL_HEIGHT)),
        })),
        // Avoid GPUI's hidden-titlebar WM_NCCALCSIZE frame insets on borderless PopUp windows.
        titlebar: Some(TitlebarOptions {
            title: None,
            appears_transparent: false,
            traffic_light_position: None,
        }),
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let handle = cx.open_window(options, |window, cx| {
        window.on_window_should_close(cx, |_, _| false);
        cx.new(|cx| PillView::new(store, cx))
    })?;
    Ok(handle)
}

fn open_popover_window(
    store: Entity<QuotaStore>,
    cache: &mut WindowCache<PopoverView>,
    height: f32,
    cx: &mut AsyncApp,
) -> anyhow::Result<WindowHandle<PopoverView>> {
    let previous = cache.view.clone();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(100.0), px(100.0)),
            size: size(px(POPOVER_WIDTH), px(height)),
        })),
        // Avoid GPUI's hidden-titlebar WM_NCCALCSIZE frame insets on borderless PopUp windows.
        titlebar: Some(TitlebarOptions {
            title: None,
            appears_transparent: false,
            traffic_light_position: None,
        }),
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Blurred,
        ..Default::default()
    };

    let handle = cx.open_window(options, |window, cx| {
        window.on_window_should_close(cx, |_, _| false);
        let view = previous.unwrap_or_else(|| cx.new(|cx| PopoverView::new(store, cx)));
        view.update(cx, |view, cx| view.attach_window(window, cx));
        view
    })?;
    cache.view = None;
    if let Some(hwnd) = window_hwnd(cx, handle.into()) {
        win32::configure_floating_window(hwnd, false);
        win32::apply_rounded_corners(hwnd);
    }
    Ok(handle)
}

pub(super) fn window_hwnd(cx: &mut AsyncApp, handle: gpui::AnyWindowHandle) -> Option<isize> {
    cx.update_window(handle, |_, window, _| win32::hwnd_from_window(window))
        .ok()
        .flatten()
}

pub(super) fn window_scale(cx: &mut AsyncApp, handle: gpui::AnyWindowHandle) -> f32 {
    cx.update_window(handle, |_, window, _| window.scale_factor())
        .unwrap_or(1.0)
}

pub(super) fn sync_pill_geometry(
    cx: &mut AsyncApp,
    handle: &WindowHandle<PillView>,
    store: &Entity<QuotaStore>,
    hovered: bool,
    fullscreen_hidden: bool,
) {
    let Ok(cfg) = cx.read_entity(store, |s, _| s.config.desktop.clone()) else {
        return;
    };
    let visible = cfg.show_pill && !fullscreen_hidden;
    let logical_w = if cfg.pill_mode == "quota-tps" {
        PILL_WIDTH_TPS
    } else {
        PILL_WIDTH_QUOTA
    };

    // Phase 1: Read HWND & scale factor, then release AppCell borrow before Win32 calls.
    let Ok(Some((hwnd, scale))) = cx.update_window((*handle).into(), |_, window, _| {
        win32::hwnd_from_window(window).map(|h| (h, window.scale_factor()))
    }) else {
        return;
    };

    // Phase 2: Perform Win32 positioning/sizing outside any AppCell borrow so WM_SIZE updates
    // GPUI's viewport_size cleanly.
    if !visible {
        win32::set_window_visible(hwnd, false, false);
        let _ = cx.update_entity(store, |s, cx| {
            if s.pill_docked {
                s.pill_docked = false;
                cx.notify();
            }
        });
        return;
    }

    let desired = cfg.pill_x.zip(cfg.pill_y);
    let (screen, work) = win32::monitor_bounds_for_window(Some(hwnd), desired);
    let placed = win32::place_pill(
        screen,
        work,
        scale,
        (logical_w, PILL_HEIGHT),
        desired,
        cfg.pill_auto_dock,
        hovered,
    );
    win32::set_window_rect(hwnd, placed.rect, Some(true), false);
    #[cfg(windows)]
    crate::taskbar::sync_pill_order(hwnd as _);

    // Phase 3: Sync docked visual state and ensure repaint.
    let _ = cx.update_entity(store, |s, cx| {
        if s.pill_docked != placed.docked {
            s.pill_docked = placed.docked;
            cx.notify();
        }
    });
}

pub(super) fn visible_pill_rect(
    cx: &AsyncApp,
    store: &Entity<QuotaStore>,
    pill_hwnd: Option<isize>,
    fullscreen_hidden: bool,
) -> Option<ScreenRect> {
    let show_pill = cx
        .read_entity(store, |s, _| s.config.desktop.show_pill)
        .unwrap_or(false);
    if !show_pill || fullscreen_hidden {
        return None;
    }
    pill_hwnd.and_then(win32::window_rect)
}

pub(super) fn resolve_popover_anchor(
    anchor_kind: PopoverAnchorKind,
    pill_rect: Option<ScreenRect>,
) -> Option<ScreenRect> {
    match anchor_kind {
        PopoverAnchorKind::Pill => pill_rect,
        PopoverAnchorKind::Tray(rect) => rect.or(pill_rect),
    }
}

fn compute_popover_rect(
    hwnd: isize,
    anchor: Option<ScreenRect>,
    pill_rect: Option<ScreenRect>,
    scale: f32,
    desired_height: f32,
) -> ScreenRect {
    let ref_pt = anchor
        .or(pill_rect)
        .map(|r| (r.x + r.width / 2, r.y + r.height / 2))
        .or_else(win32::cursor_position);
    let (_screen, work) = win32::monitor_bounds_for_window(Some(hwnd), ref_pt);
    win32::place_popover(
        work,
        anchor,
        pill_rect,
        scale,
        POPOVER_WIDTH,
        desired_height,
    )
}

pub(super) fn show_popover(
    cx: &mut AsyncApp,
    cache: &mut WindowCache<PopoverView>,
    store: &Entity<QuotaStore>,
    anchor: Option<ScreenRect>,
    pill_rect: Option<ScreenRect>,
    activate: bool,
) {
    let desired_height = cx
        .read_entity(store, |s, _| s.desired_popover_height())
        .unwrap_or(POPOVER_DEFAULT_HEIGHT);

    if cache.handle.is_none() {
        match open_popover_window(store.clone(), cache, desired_height, cx) {
            Ok(handle) => cache.handle = Some(handle),
            Err(error) => {
                crate::log_error(&format!("创建快查失败: {error:#}"));
                return;
            }
        }
    }
    cache.shown();
    let Some(handle) = &cache.handle else { return };
    // Phase 1: Read HWND & scale factor, then release AppCell borrow.
    let Ok(Some((hwnd, scale))) = cx.update_window((*handle).into(), |_, window, _| {
        win32::hwnd_from_window(window).map(|h| (h, window.scale_factor()))
    }) else {
        return;
    };

    // Phase 2: Position, resize, and show outside AppCell borrow so WM_SIZE updates GPUI's
    // viewport_size and DirectX swapchain together.
    let rect = compute_popover_rect(hwnd, anchor, pill_rect, scale, desired_height);
    win32::set_window_rect(hwnd, rect, Some(true), activate);

    // If moving to a monitor with a different DPI changed the scale factor, re-fit once.
    let new_scale = window_scale(cx, (*handle).into());
    if (new_scale - scale).abs() > 0.01 {
        let adjusted = compute_popover_rect(hwnd, anchor, pill_rect, new_scale, desired_height);
        if adjusted != rect {
            win32::set_window_rect(hwnd, adjusted, None, false);
        }
    }

    // Phase 3: Update store visibility & request frame. Focus state is confirmed by
    // observe_window_activation when WM_ACTIVATE arrives.
    let _ = cx.update_entity(store, |s, cx| {
        s.popover_visible = true;
        if !activate {
            s.popover_focused = false;
        }
        cx.notify();
    });
    let _ = cx.update_window((*handle).into(), |_, window, _| window.refresh());
}

pub(super) fn resize_visible_popover(
    cx: &mut AsyncApp,
    handle: &WindowHandle<PopoverView>,
    store: &Entity<QuotaStore>,
    anchor: Option<ScreenRect>,
    pill_rect: Option<ScreenRect>,
) {
    let desired_height = cx
        .read_entity(store, |s, _| s.desired_popover_height())
        .unwrap_or(POPOVER_DEFAULT_HEIGHT);
    let Ok(Some((hwnd, scale))) = cx.update_window((*handle).into(), |_, window, _| {
        win32::hwnd_from_window(window).map(|h| (h, window.scale_factor()))
    }) else {
        return;
    };
    let rect = compute_popover_rect(hwnd, anchor, pill_rect, scale, desired_height);
    if win32::window_rect(hwnd) != Some(rect) {
        // Resize/reposition without toggling visibility or stealing focus.
        win32::set_window_rect(hwnd, rect, None, false);
        let _ = cx.update_window((*handle).into(), |_, window, _| window.refresh());
    }
}

pub(super) fn hide_popover(
    cx: &mut AsyncApp,
    cache: &mut WindowCache<PopoverView>,
    store: &Entity<QuotaStore>,
) {
    if let Some(hwnd) = cache.hwnd(cx) {
        win32::set_window_visible(hwnd, false, false);
    }
    let _ = cx.update_entity(store, |s, cx| {
        s.popover_visible = false;
        s.popover_focused = false;
        cx.notify();
    });
    cache.hidden(cx);
}

pub(super) fn open_main_panel_window(
    cx: &mut AsyncApp,
    store: Entity<QuotaStore>,
    cache: &mut WindowCache<MainPanelView>,
    placement: Option<win32::MainPlacement>,
) -> anyhow::Result<WindowHandle<MainPanelView>> {
    let tx_close = cx
        .read_entity(&store, |s, _| s.tx.clone())
        .map_err(|err| anyhow::anyhow!("读取主面板状态失败: {err}"))?;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(120.0), px(80.0)),
            size: size(px(MAIN_PANEL_DEFAULT_WIDTH), px(MAIN_PANEL_DEFAULT_HEIGHT)),
        })),
        titlebar: Some(TitlebarOptions {
            title: Some("AI Quota · 主面板".into()),
            appears_transparent: false,
            traffic_light_position: None,
        }),
        focus: false,
        show: false,
        kind: WindowKind::Normal,
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        window_min_size: Some(size(px(MAIN_PANEL_MIN_WIDTH), px(MAIN_PANEL_MIN_HEIGHT))),
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };

    let store_for_view = store.clone();
    let previous = cache.view.clone();
    let handle = cx.open_window(options, move |window, cx| {
        let tx = tx_close.clone();
        window.on_window_should_close(cx, move |_, _| {
            let _ = tx.send(HostCommand::HideMainPanel);
            false
        });
        let view = previous.unwrap_or_else(|| cx.new(|cx| MainPanelView::new(store_for_view, cx)));
        view.update(cx, |view, cx| view.attach_window(window, cx));
        view
    })?;

    cache.view = None;
    // Apply placement outside GPUI borrows. SetWindowPlacement also shows
    // the window, so postpone it until the title bar theme has been applied.
    if let Some(hwnd) = window_hwnd(cx, handle.into()) {
        win32::apply_main_window_icon(hwnd, APP_ICON_PNG);
        if placement.is_none() {
            let scale = window_scale(cx, handle.into());
            let (_screen, work) =
                win32::monitor_bounds_for_window(Some(hwnd), win32::cursor_position());
            let rect = win32::place_main_panel(work, scale);
            if win32::window_rect(hwnd) != Some(rect) {
                win32::set_main_window_rect(hwnd, rect);
            }
        }
    }

    Ok(handle)
}

pub(super) fn show_main_panel(
    cx: &mut AsyncApp,
    handle: &WindowHandle<MainPanelView>,
    store: &Entity<QuotaStore>,
    placement: Option<win32::MainPlacement>,
) {
    let theme_pref = cx
        .read_entity(store, |s, _| s.config.desktop.theme.clone())
        .unwrap_or_else(|_| "dark".to_owned());
    if let Ok(Some((hwnd, dark))) = cx.update_window((*handle).into(), |_, window, _| {
        let dark = ResolvedTheme::resolve(&theme_pref, window.appearance()) == ResolvedTheme::Dark;
        win32::hwnd_from_window(window).map(|h| (h, dark))
    }) {
        win32::sync_main_window_theme(hwnd, dark);
        if let Some(placement) = placement {
            win32::restore_placement(hwnd, placement);
        }
        win32::show_main_window(hwnd);
    }
    let _ = cx.update_entity(store, |s, cx| {
        s.main_panel_visible = true;
        cx.notify();
    });
    let _ = cx.update_window((*handle).into(), |_, window, _| window.refresh());
}

pub(super) fn hide_main_panel(
    cx: &mut AsyncApp,
    handle: &WindowHandle<MainPanelView>,
    store: &Entity<QuotaStore>,
) {
    if let Some(hwnd) = window_hwnd(cx, (*handle).into()) {
        win32::hide_main_window(hwnd);
    }
    let _ = cx.update_entity(store, |s, cx| {
        s.main_panel_visible = false;
        cx.notify();
    });
}

pub(super) fn sync_main_panel_theme(
    cx: &mut AsyncApp,
    handle: &WindowHandle<MainPanelView>,
    store: &Entity<QuotaStore>,
) {
    let theme_pref = cx
        .read_entity(store, |s, _| s.config.desktop.theme.clone())
        .unwrap_or_else(|_| "dark".to_owned());
    if let Ok(Some((hwnd, dark))) = cx.update_window((*handle).into(), |_, window, _| {
        let dark = ResolvedTheme::resolve(&theme_pref, window.appearance()) == ResolvedTheme::Dark;
        win32::hwnd_from_window(window).map(|h| (h, dark))
    }) {
        win32::sync_main_window_theme(hwnd, dark);
    }
}
