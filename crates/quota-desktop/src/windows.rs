use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use quota_core::config::DesktopConfig;
use quota_core::{DashboardViewModel, PillSnapshot};
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, PhysicalPosition, Theme, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

use crate::desktop::{AppState, TrayControls, TRAY_ID};
use crate::vibrancy::{
    apply_popover_vibrancy, apply_rect, install_pill_window_handlers, is_fullscreen_app_active,
    place_pill, place_pill_after_drag, position_popover, start_pill_move, target_monitor,
    PillBounds, PillPlacement, ScreenRect, POPOVER_MAX_HEIGHT,
};

const POPOVER_BLUR_DEBOUNCE: Duration = Duration::from_millis(150);
const POPOVER_HOVER_DELAY: Duration = Duration::from_millis(240);
const POPOVER_LEAVE_DELAY: Duration = Duration::from_millis(320);

#[derive(Clone, Copy, Default)]
pub enum PopoverAnchor {
    #[default]
    Pill,
    Tray(Option<ScreenRect>),
}

#[derive(Default)]
pub struct WindowLayout {
    popover_anchor: PopoverAnchor,
    popover_height: Option<u32>,
    last_popover_blur: Option<Instant>,
    popover_blurred_to_pill: bool,
    pill_hovered: bool,
    #[cfg(target_os = "windows")]
    pill_hidden_natively: bool,
    pill_pointer_origin: Option<PhysicalPosition<i32>>,
    popover_hovered: bool,
    hover_popover: Option<HoverPopover>,
    hover_timer: Option<HoverTimer>,
}

impl WindowLayout {
    fn pill_is_dragging(&self, state: &AppState) -> bool {
        self.pill_pointer_origin.is_some() || state.pill_dragging.load(Ordering::Acquire)
    }

    fn end_popover_hover(&mut self) {
        self.hover_timer = None;
        self.hover_popover = None;
        self.popover_hovered = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverPopover {
    Preview,
    Focused,
}

#[derive(serde::Deserialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum PillDragUpdate {
    Native,
    Move { dx: i32, dy: i32 },
    Finish,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverAction {
    Open,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PopoverBlurSource {
    Pill,
    Popover,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct HoverTimer {
    action: HoverAction,
    deadline: Instant,
}

pub fn run(app: &AppHandle, job: impl FnOnce(&AppHandle) -> Result<()> + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(err) = job(&app) {
            eprintln!("桌面窗口操作失败: {err:#}");
        }
    });
}

fn parse_window_theme(theme: &str) -> Option<Theme> {
    match theme.trim().to_ascii_lowercase().as_str() {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

fn configured_theme(app: &AppHandle) -> String {
    app.state::<AppState>()
        .hub
        .config()
        .map(|config| config.desktop.theme)
        .unwrap_or_else(|_| "dark".to_owned())
}

fn apply_window_theme(window: &WebviewWindow, theme: &str) {
    let target = parse_window_theme(theme);
    if window.label() == "popover" {
        let resolved = target.or_else(|| window.theme().ok());
        apply_popover_vibrancy(window, matches!(resolved, Some(Theme::Light)));
    } else {
        let _ = window.set_theme(target);
    }
}

pub fn sync_theme(app: &AppHandle, theme: &str) {
    for label in ["dashboard", "popover"] {
        if let Some(window) = app.get_webview_window(label) {
            apply_window_theme(&window, theme);
        }
    }
}

fn ensure_window(app: &AppHandle, label: &str) -> Result<WebviewWindow> {
    if let Some(window) = app.get_webview_window(label) {
        return Ok(window);
    }
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == label)
        .ok_or_else(|| anyhow!("找不到窗口配置 {label}"))?;
    let window = WebviewWindowBuilder::from_config(app, config)?.build()?;
    match label {
        "pill" => {
            install_pill_window_handlers(&window)?;
            let app = app.clone();
            window.on_window_event(move |event| match event {
                WindowEvent::ScaleFactorChanged { .. } => run(&app, sync_pill),
                WindowEvent::Focused(false) => run(&app, |app| {
                    dismiss_blurred_popover(app, PopoverBlurSource::Pill)
                }),
                _ => {}
            });
        }
        "popover" => {
            apply_window_theme(&window, &configured_theme(app));
            #[cfg(target_os = "windows")]
            install_popover_focus_handler(&window)?;
            let app = app.clone();
            window.on_window_event(move |event| match event {
                WindowEvent::Focused(false) => run(&app, |app| {
                    dismiss_blurred_popover(app, PopoverBlurSource::Popover)
                }),
                WindowEvent::ThemeChanged(theme) => {
                    let is_light = matches!(theme, Theme::Light);
                    run(&app, move |app| {
                        if parse_window_theme(&configured_theme(app)).is_none() {
                            if let Some(popover) = app.get_webview_window("popover") {
                                apply_popover_vibrancy(&popover, is_light);
                            }
                        }
                        Ok(())
                    });
                }
                _ => {}
            });
        }
        "dashboard" => {
            apply_window_theme(&window, &configured_theme(app));
            let dashboard = window.clone();
            window.on_window_event(move |event| match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let _ = set_visible(&dashboard, false);
                }
                WindowEvent::Focused(true) => {
                    run(dashboard.app_handle(), |app| {
                        sync_dashboard_snapshot(app, "dashboard")
                    });
                }
                _ => {}
            });
        }
        _ => {}
    }
    Ok(window)
}

pub fn is_visible(window: &WebviewWindow) -> bool {
    window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false)
}

fn set_visible(window: &WebviewWindow, visible: bool) -> Result<bool> {
    if window.is_visible()? == visible {
        return Ok(false);
    }
    if visible {
        window.show()?;
    } else {
        window.hide()?;
    }
    emit_visibility(window, visible)?;
    Ok(true)
}

fn emit_visibility(window: &WebviewWindow, visible: bool) -> Result<()> {
    window.emit_to(
        EventTarget::webview_window(window.label()),
        "quota:window-visibility",
        visible,
    )?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn set_native_visibility(
    window: &WebviewWindow,
    visible: bool,
    release_hidden_focus: Option<fn(&WebviewWindow)>,
) -> Result<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOWNA};

    if window.is_visible()? == visible {
        return Ok(false);
    }
    let visibility = if visible { SW_SHOWNA } else { SW_HIDE };
    let hwnd = window.hwnd()?.0 as usize;
    let native_window = window.clone();
    window.run_on_main_thread(move || {
        if let Some(release_focus) = release_hidden_focus.filter(|_| visible) {
            release_focus(&native_window);
        }
        unsafe { ShowWindow(hwnd as _, visibility) };
        if let Some(release_focus) = release_hidden_focus.filter(|_| !visible) {
            release_focus(&native_window);
        }
    })?;
    Ok(true)
}

fn set_popover_visible(popover: &WebviewWindow, visible: bool, preview: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    if preview {
        // Keep Tao's visibility state hidden until the preview is promoted.
        if set_native_visibility(popover, visible, Some(release_hidden_popover_focus))? {
            emit_visibility(popover, visible)?;
        }
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    let _ = preview;
    set_visible(popover, visible)?;
    #[cfg(target_os = "windows")]
    if !visible {
        let hidden = popover.clone();
        // Queue this after Tao's hide on the thread that owns the window and its input queue.
        popover.run_on_main_thread(move || release_hidden_popover_focus(&hidden))?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn release_hidden_popover_focus(popover: &WebviewWindow) {
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetActiveWindow, GetFocus, SetActiveWindow, SetFocus,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, IsWindowVisible, GA_ROOT};

    let Ok(hwnd) = popover.hwnd().map(|handle| handle.0) else {
        return;
    };
    unsafe {
        if IsWindowVisible(hwnd) != 0 {
            return;
        }
        let mut fallback_pill = None;
        // A hidden quick view can remain active in our queue when Windows has no foreground
        // window. Transfer that activation locally so a preview cannot inherit it.
        if GetActiveWindow() == hwnd {
            let app = popover.app_handle();
            let next = ["pill", "dashboard"].into_iter().find_map(|label| {
                let window = app.get_webview_window(label).filter(is_visible)?;
                Some((label, window.hwnd().ok()?.0))
            });
            if let Some((label, next)) = next {
                SetActiveWindow(next);
                fallback_pill = (label == "pill").then_some(next);
            }
        }
        let focused = GetFocus();
        if !focused.is_null() {
            let root = GetAncestor(focused, GA_ROOT);
            // The capsule can take activation as a fallback without taking keyboard input.
            if root == hwnd || fallback_pill == Some(root) {
                SetFocus(null_mut());
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn install_popover_focus_handler(popover: &WebviewWindow) -> Result<()> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, MA_ACTIVATE, WM_MOUSEACTIVATE, WM_NCACTIVATE,
        WM_NCDESTROY, WS_EX_NOACTIVATE,
    };

    unsafe extern "system" fn focus_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            unsafe {
                RemoveWindowSubclass(hwnd, Some(focus_proc), id);
                drop(Box::from_raw(data as *mut AppHandle));
            }
            return unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
        }
        // Clicking anywhere inside a non-activating hover preview promotes it to a regular,
        // focused quick view so keyboard shortcuts (R / Esc) immediately work.
        if msg == WM_MOUSEACTIVATE {
            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            if ex_style & WS_EX_NOACTIVATE != 0 {
                unsafe {
                    SetWindowLongW(hwnd, GWL_EXSTYLE, (ex_style & !WS_EX_NOACTIVATE) as i32);
                }
                // SAFETY: the subclass owns a live boxed handle until WM_NCDESTROY.
                let app = unsafe { &*(data as *mut AppHandle) };
                run(app, focus_popover);
                return MA_ACTIVATE as LRESULT;
            }
        }
        // Frame painting can report activation after focus has already moved elsewhere.
        // Tao uses this message for focus tracking, so consume stale activation requests.
        if msg == WM_NCACTIVATE && wp != 0 && unsafe { GetActiveWindow() } != hwnd {
            return 1;
        }
        unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
    }

    let hwnd = popover.hwnd()?.0 as usize;
    let app = popover.app_handle().clone();
    popover.run_on_main_thread(move || {
        let data = Box::into_raw(Box::new(app));
        // SAFETY: installation runs on the owner thread; WM_NCDESTROY frees data.
        if unsafe { SetWindowSubclass(hwnd as HWND, Some(focus_proc), 1, data as usize) } == 0 {
            // SAFETY: installation failed, so this code still owns the allocation.
            unsafe { drop(Box::from_raw(data)) };
            eprintln!("无法同步快查窗口的焦点状态");
        }
    })?;
    Ok(())
}

pub fn publish_dashboard(app: &AppHandle, vm: &DashboardViewModel) {
    for label in ["popover", "dashboard"] {
        if app
            .get_webview_window(label)
            .as_ref()
            .is_some_and(is_visible)
        {
            let _ = app.emit_to(
                EventTarget::webview_window(label),
                "quota:dashboard-updated",
                vm,
            );
        }
    }
}

pub fn publish_pill(app: &AppHandle, pill: &PillSnapshot) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(&pill.tooltip_text));
    }
    if app
        .get_webview_window("pill")
        .as_ref()
        .is_some_and(is_visible)
    {
        let _ = app.emit_to(
            EventTarget::webview_window("pill"),
            "quota:pill-updated",
            pill,
        );
    }
}

fn sync_dashboard_snapshot(app: &AppHandle, label: &str) -> Result<()> {
    let Some(window) = app.get_webview_window(label).filter(is_visible) else {
        return Ok(());
    };
    let vm = app.state::<AppState>().hub.current_dashboard()?;
    if is_visible(&window) {
        app.emit_to(
            EventTarget::webview_window(label),
            "quota:dashboard-updated",
            vm,
        )?;
    }
    Ok(())
}

fn visible_pill_bounds(app: &AppHandle, layout: &WindowLayout) -> Option<ScreenRect> {
    let pill = app.get_webview_window("pill").filter(is_visible)?;
    let actual_bounds = || ScreenRect::from_window(&pill).ok();
    let state = app.state::<AppState>();
    if layout.pill_hovered || layout.pill_is_dragging(&state) {
        return actual_bounds();
    }
    // Reserve the expanded bounds when the capsule is docked and can still expand.
    state
        .hub
        .config()
        .ok()
        .filter(|config| config.desktop.pill_auto_dock)
        .and_then(|config| pill_placement(app, &config.desktop, true).ok())
        .map(|placement| ScreenRect {
            origin: placement.position,
            size: placement.size,
        })
        .or_else(actual_bounds)
}

fn layout_popover(app: &AppHandle, popover: &WebviewWindow, layout: &WindowLayout) -> Result<()> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "popover")
        .ok_or_else(|| anyhow!("找不到快查窗口配置"))?;
    let pill = visible_pill_bounds(app, layout);
    let anchor = match layout.popover_anchor {
        PopoverAnchor::Pill => pill,
        PopoverAnchor::Tray(rect) => rect,
    }
    .or_else(|| {
        app.tray_by_id(TRAY_ID)
            .and_then(|tray| tray.rect().ok().flatten())
            .map(ScreenRect::from_tray)
    });
    position_popover(
        app,
        popover,
        anchor,
        pill,
        config.width,
        layout.popover_height.unwrap_or(config.height as u32),
    )
}

pub fn show_popover(
    app: &AppHandle,
    anchor: PopoverAnchor,
    toggle: bool,
    guard_blur: bool,
) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    layout.hover_timer = None;
    if let Some(popover) = app.get_webview_window("popover").filter(is_visible) {
        if toggle && layout.hover_popover.is_none() {
            return hide_popover_locked(app, &mut layout);
        }
        focus_visible_popover(
            &popover,
            layout.hover_popover == Some(HoverPopover::Preview),
        )?;
        layout.popover_blurred_to_pill = false;
        layout.end_popover_hover();
        drop(layout);
        return sync_dashboard_snapshot(app, "popover");
    }
    if guard_blur
        && layout
            .last_popover_blur
            .is_some_and(|blur| blur.elapsed() < POPOVER_BLUR_DEBOUNCE)
    {
        return Ok(());
    }
    reveal_popover(app, &mut layout, anchor, false)?;
    drop(layout);
    sync_dashboard_snapshot(app, "popover")
}

fn reveal_popover(
    app: &AppHandle,
    layout: &mut WindowLayout,
    anchor: PopoverAnchor,
    preview: bool,
) -> Result<()> {
    let popover = ensure_window(app, "popover")?;
    layout.popover_anchor = anchor;
    layout_popover(app, &popover, layout)?;
    popover.set_focusable(!preview)?;
    set_popover_visible(&popover, true, preview)?;
    layout.popover_blurred_to_pill = false;
    layout.hover_popover = preview.then_some(HoverPopover::Preview);
    layout.popover_hovered = false;
    if !preview {
        popover.set_focus()?;
    }
    Ok(())
}

fn dismiss_blurred_popover(app: &AppHandle, source: PopoverBlurSource) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    if layout.hover_popover.is_some()
        || (source == PopoverBlurSource::Pill && !layout.popover_blurred_to_pill)
    {
        return Ok(());
    }
    let Some(popover) = app.get_webview_window("popover").filter(is_visible) else {
        return Ok(());
    };
    if popover.is_focused()? {
        layout.popover_blurred_to_pill = false;
        return Ok(());
    }
    // In click mode, a press can focus the pill before the release toggles the popover.
    let pill_focused = app
        .get_webview_window("pill")
        .is_some_and(|pill| pill.is_focused().unwrap_or(false));
    if pill_focused && !state.hub.config()?.desktop.pill_hover_popover {
        layout.popover_blurred_to_pill = true;
        return Ok(());
    }
    layout.last_popover_blur = Some(Instant::now());
    hide_popover_locked(app, &mut layout)
}

fn schedule_hover(app: &AppHandle, layout: &mut WindowLayout, action: Option<HoverAction>) {
    if layout.hover_timer.map(|timer| timer.action) == action {
        return;
    }
    layout.hover_timer = action.map(|action| HoverTimer {
        action,
        deadline: Instant::now()
            + match action {
                HoverAction::Open => POPOVER_HOVER_DELAY,
                HoverAction::Close => POPOVER_LEAVE_DELAY,
            },
    });
    if let Some(timer) = layout.hover_timer {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep_until(timer.deadline.into()).await;
            run(&app, move |app| apply_hover_timer(app, timer));
        });
    }
}

fn apply_hover_timer(app: &AppHandle, timer: HoverTimer) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    if layout.hover_timer != Some(timer) {
        return Ok(());
    }
    layout.hover_timer = None;
    match timer.action {
        HoverAction::Open => {
            let config = state.hub.config()?.desktop;
            if !config.pill_hover_popover
                || !layout.pill_hovered
                || layout.pill_is_dragging(&state)
                || !pill_should_be_visible(
                    &config,
                    config.pill_hide_fullscreen && is_fullscreen_app_active(),
                )
                || !app
                    .get_webview_window("pill")
                    .as_ref()
                    .is_some_and(is_visible)
                || app
                    .get_webview_window("popover")
                    .as_ref()
                    .is_some_and(is_visible)
            {
                return Ok(());
            }
            reveal_popover(app, &mut layout, PopoverAnchor::Pill, true)?;
            drop(layout);
            sync_dashboard_snapshot(app, "popover")
        }
        HoverAction::Close => close_hover_preview(app, &mut layout),
    }
}

fn update_hover_popover(app: &AppHandle, layout: &mut WindowLayout) -> Result<()> {
    let action = (!layout.pill_hovered && !layout.popover_hovered).then_some(HoverAction::Close);
    schedule_hover(app, layout, action);
    if !layout.pill_hovered && layout.popover_hovered {
        if let Some(popover) = app.get_webview_window("popover").filter(is_visible) {
            let preview = layout.hover_popover == Some(HoverPopover::Preview);
            if preview || !popover.is_focused()? {
                focus_visible_popover(&popover, preview)?;
                layout.hover_popover = Some(HoverPopover::Focused);
            }
        }
    }
    Ok(())
}

pub fn set_pill_hovered(app: &AppHandle, hovered: bool, allow_preview: bool) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    let config = state.hub.config()?.desktop;
    let dragging = layout.pill_is_dragging(&state);
    if layout.pill_hovered != hovered {
        layout.pill_hovered = hovered;
        if !dragging {
            if let Some(pill) = app.get_webview_window("pill").filter(is_visible) {
                apply_pill_position(app, &pill, &config, hovered)?;
            }
        }
    }
    if layout.hover_popover.is_some() {
        return update_hover_popover(app, &mut layout);
    }
    let action = (hovered && allow_preview && config.pill_hover_popover && !dragging)
        .then_some(HoverAction::Open);
    schedule_hover(app, &mut layout, action);
    Ok(())
}

pub fn set_popover_hovered(app: &AppHandle, hovered: bool) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    if layout.hover_popover.is_some() && layout.popover_hovered != hovered {
        layout.popover_hovered = hovered;
        update_hover_popover(app, &mut layout)?;
    }
    Ok(())
}

pub fn resize_popover(app: &AppHandle, content_height: u32) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    let height = Some(content_height.clamp(120, POPOVER_MAX_HEIGHT));
    if layout.popover_height != height {
        layout.popover_height = height;
        if let Some(popover) = app.get_webview_window("popover").filter(is_visible) {
            layout_popover(app, &popover, &layout)?;
        }
    }
    Ok(())
}

pub fn focus_popover(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    let Some(mode) = layout.hover_popover else {
        return Ok(());
    };
    if mode == HoverPopover::Preview {
        let Some(popover) = app.get_webview_window("popover").filter(is_visible) else {
            return Ok(());
        };
        focus_visible_popover(&popover, true)?;
    }
    layout.popover_blurred_to_pill = false;
    layout.end_popover_hover();
    Ok(())
}

fn focus_visible_popover(popover: &WebviewWindow, preview: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    if preview {
        // The preview is already visible through Win32. Restore Tao's visible state
        // before changing its focusable flag, which can otherwise hide the window.
        popover.show()?;
    }
    #[cfg(not(target_os = "windows"))]
    let _ = preview;
    popover.set_focusable(true)?;
    popover.set_focus()?;
    Ok(())
}

pub fn hide_popover(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    hide_popover_locked(app, &mut layout)
}

fn hide_popover_locked(app: &AppHandle, layout: &mut WindowLayout) -> Result<()> {
    if let Some(popover) = app.get_webview_window("popover") {
        set_popover_visible(
            &popover,
            false,
            layout.hover_popover == Some(HoverPopover::Preview),
        )?;
    }
    layout.popover_blurred_to_pill = false;
    layout.end_popover_hover();
    Ok(())
}

fn close_hover_preview(app: &AppHandle, layout: &mut WindowLayout) -> Result<()> {
    layout.hover_timer = None;
    if layout.hover_popover.is_some() {
        hide_popover_locked(app, layout)?;
    }
    Ok(())
}

fn suspend_hover_preview(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    close_hover_preview(app, &mut layout)
}

#[cfg(target_os = "windows")]
pub fn suspend_pill_drag_preview(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    if state.pill_dragging.load(Ordering::Acquire) {
        close_hover_preview(app, &mut layout)?;
    }
    Ok(())
}

pub fn open_dashboard(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    hide_popover_locked(app, &mut layout)?;
    let dashboard = ensure_window(app, "dashboard")?;
    dashboard.unminimize()?;
    set_visible(&dashboard, true)?;
    dashboard.set_focus()?;
    drop(layout);
    sync_dashboard_snapshot(app, "dashboard")
}

fn pill_logical_size(app: &AppHandle) -> Result<(f64, f64)> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "pill")
        .ok_or_else(|| anyhow!("找不到胶囊窗口配置"))?;
    Ok((config.width, config.height))
}

fn pill_placement(app: &AppHandle, config: &DesktopConfig, hovered: bool) -> Result<PillPlacement> {
    let desired = config
        .pill_x
        .zip(config.pill_y)
        .map(|(x, y)| PhysicalPosition::new(x, y));
    let monitor = target_monitor(
        app,
        desired.map(|origin| ScreenRect {
            origin,
            size: tauri::PhysicalSize::new(1, 1),
        }),
    )?;
    Ok(place_pill(
        PillBounds::from_monitor(&monitor),
        monitor.scale_factor(),
        pill_logical_size(app)?,
        desired,
        config.pill_auto_dock,
        hovered,
    ))
}

fn apply_pill_position(
    app: &AppHandle,
    pill: &WebviewWindow,
    config: &DesktopConfig,
    hovered: bool,
) -> Result<()> {
    let placement = pill_placement(app, config, hovered)?;
    apply_rect(pill, placement.position, placement.size)
}

fn pill_should_be_visible(config: &DesktopConfig, fullscreen: bool) -> bool {
    config.show_pill && !(config.pill_hide_fullscreen && fullscreen)
}

fn set_pill_visible(
    pill: &WebviewWindow,
    visible: bool,
    layout: &mut WindowLayout,
) -> Result<bool> {
    #[cfg(target_os = "windows")]
    if !visible || layout.pill_hidden_natively {
        // Pair the native hide and show. Tao keeps the pill logically visible for
        // explicit focus requests, while a background restore uses SW_SHOWNA.
        let changed = set_native_visibility(pill, visible, None)?;
        if visible || changed {
            layout.pill_hidden_natively = !visible;
        }
        if changed {
            emit_visibility(pill, visible)?;
        }
        return Ok(changed);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = layout;
    set_visible(pill, visible)
}

pub fn sync_pill(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    if apply_pill_visibility(app)? {
        let current = state.hub.current_pill()?;
        if app
            .get_webview_window("pill")
            .as_ref()
            .is_some_and(is_visible)
        {
            app.emit_to(
                EventTarget::webview_window("pill"),
                "quota:pill-updated",
                current,
            )?;
        }
    }
    Ok(())
}

pub fn show_initial_pill(app: &AppHandle) -> Result<()> {
    apply_pill_visibility(app).map(|_| ())
}

fn apply_pill_visibility(app: &AppHandle) -> Result<bool> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    let config = state.hub.config()?.desktop;
    let fullscreen = config.show_pill && config.pill_hide_fullscreen && is_fullscreen_app_active();
    let visible = pill_should_be_visible(&config, fullscreen);
    #[cfg(target_os = "windows")]
    if app.get_webview_window("pill").is_none() {
        layout.pill_hidden_natively = false;
    }
    if !visible || !config.pill_hover_popover {
        close_hover_preview(app, &mut layout)?;
    }
    if !visible {
        layout.pill_hovered = false;
        layout.pill_pointer_origin = None;
        if let Some(pill) = app.get_webview_window("pill") {
            set_pill_visible(&pill, false, &mut layout)?;
        }
        return Ok(false);
    }
    let pill = ensure_window(app, "pill")?;
    let dragging = layout.pill_is_dragging(&state);
    if !dragging {
        apply_pill_position(app, &pill, &config, layout.pill_hovered)?;
    }
    let shown = set_pill_visible(&pill, true, &mut layout)?;
    #[cfg(windows)]
    if !dragging {
        crate::taskbar::sync_pill_order(&pill)?;
    }
    Ok(shown)
}

pub fn update_pill_drag(pill: &WebviewWindow, update: PillDragUpdate) -> Result<()> {
    let app = pill.app_handle();
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    match update {
        PillDragUpdate::Native => {
            drop(layout);
            start_pill_move(pill)?;
        }
        PillDragUpdate::Move { dx, dy } if is_visible(pill) => {
            let origin = if let Some(origin) = layout.pill_pointer_origin {
                origin
            } else {
                close_hover_preview(app, &mut layout)?;
                let normal_width = pill_logical_size(app)?.0 * pill.scale_factor()?;
                if f64::from(pill.outer_size()?.width) < normal_width / 2.0 {
                    apply_pill_position(app, pill, &state.hub.config()?.desktop, true)?;
                }
                let origin = pill.outer_position()?;
                layout.pill_pointer_origin = Some(origin);
                layout.pill_hovered = false;
                origin
            };
            pill.set_position(PhysicalPosition::new(
                origin.x.saturating_add(dx),
                origin.y.saturating_add(dy),
            ))?;
        }
        PillDragUpdate::Finish => {
            if layout.pill_pointer_origin.take().is_some() && is_visible(pill) {
                finish_pill_move(app, pill, &mut layout, false)?;
            }
        }
        PillDragUpdate::Move { .. } => {}
    }
    Ok(())
}

pub fn finish_pill_drag(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let mut layout = state.windows.lock().expect("window layout");
    state.pill_dragging.store(false, Ordering::Release);
    if layout.pill_pointer_origin.is_some() {
        return Ok(());
    }
    let Some(pill) = app.get_webview_window("pill").filter(is_visible) else {
        return Ok(());
    };
    finish_pill_move(app, &pill, &mut layout, true)
}

fn finish_pill_move(
    app: &AppHandle,
    pill: &WebviewWindow,
    layout: &mut WindowLayout,
    mouse: bool,
) -> Result<()> {
    let state = app.state::<AppState>();
    let observed = ScreenRect::from_window(pill)?;
    let monitor = target_monitor(app, Some(observed))?;
    let desktop = state.hub.config()?.desktop;
    let size = pill_logical_size(app)?;
    // A reflow of the collapsed strip is not a drag on platforms without a move-end event.
    if observed.size.width < (size.0 * monitor.scale_factor() / 2.0) as u32 {
        return Ok(());
    }
    close_hover_preview(app, layout)?;
    // The native move loop can end without a new pointer-enter event in the webview.
    let cursor = if mouse {
        pill.cursor_position().ok().map(|point| point.cast())
    } else {
        None
    };
    let (placement, hovered) = place_pill_after_drag(
        PillBounds::from_monitor(&monitor),
        monitor.scale_factor(),
        size,
        observed,
        desktop.pill_auto_dock,
        cursor,
        mouse && layout.pill_hovered,
    );
    let expanded = placement.expanded_position;
    state.hub.update_pill_position(expanded.x, expanded.y)?;
    layout.pill_hovered = hovered;
    apply_rect(pill, placement.position, placement.size)?;
    if let Some(popover) = app.get_webview_window("popover").filter(is_visible) {
        layout_popover(app, &popover, layout)?;
    }
    #[cfg(windows)]
    crate::taskbar::sync_pill_order(pill)?;
    let action = (hovered && desktop.pill_hover_popover).then_some(HoverAction::Open);
    schedule_hover(app, layout, action);
    Ok(())
}

pub fn show_pill_menu(app: &AppHandle) -> Result<()> {
    suspend_hover_preview(app)?;
    let pill = app
        .get_webview_window("pill")
        .ok_or_else(|| anyhow!("胶囊窗口未打开"))?;
    pill.popup_menu(&app.state::<TrayControls>().menu)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_visibility_uses_current_preferences() {
        let mut config = DesktopConfig::default();
        assert!(!pill_should_be_visible(&config, true));
        config.pill_hide_fullscreen = false;
        assert!(pill_should_be_visible(&config, true));
        config.show_pill = false;
        assert!(!pill_should_be_visible(&config, false));
    }

    #[test]
    fn theme_preferences_map_to_native_window_themes() {
        assert_eq!(parse_window_theme("light"), Some(Theme::Light));
        assert_eq!(parse_window_theme("DARK"), Some(Theme::Dark));
        assert_eq!(parse_window_theme("system"), None);
    }
}
