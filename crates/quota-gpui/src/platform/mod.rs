//! Native window operations run outside GPUI borrows because resizing can
//! synchronously call back into the application.
mod geometry;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod imp;
#[cfg(windows)]
#[path = "windows.rs"]
mod imp;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "fallback.rs"]
mod imp;

use gpui::{AsyncApp, TitlebarOptions, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub use geometry::*;
pub use imp::*;

pub const AUTOSTART_LABEL: &str = if cfg!(target_os = "macos") {
    "登录时自动启动"
} else {
    "Windows 开机自动启动"
};
pub const NOTIFICATION_LABEL: &str = if cfg!(target_os = "macos") {
    "macOS 系统提醒"
} else {
    "Windows 系统提醒"
};

pub fn native_window(window: &Window) -> Option<NativeWindow> {
    let handle = <Window as HasWindowHandle>::window_handle(window).ok()?;
    match handle.as_raw() {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(raw) => {
            // SAFETY: GPUI lends a live NSView on the UI thread for this call.
            unsafe { imp::window_from_view(raw.ns_view) }
        }
        #[cfg(not(target_os = "macos"))]
        RawWindowHandle::Win32(raw) => Some(raw.hwnd.get()),
        _ => None,
    }
}

pub fn geometry_scale(window: &Window) -> f32 {
    // AppKit frames and visibleFrame already use points, including on Retina.
    if cfg!(target_os = "macos") {
        1.0
    } else {
        window.scale_factor()
    }
}

pub fn popup_titlebar() -> Option<TitlebarOptions> {
    // GPUI needs a titlebar option on Windows to avoid WM_NCCALCSIZE
    // insets. AppKit uses the full content view when this is absent.
    (!cfg!(target_os = "macos")).then(TitlebarOptions::default)
}

#[cfg(not(target_os = "macos"))]
pub fn tray_anchor(rect: tray_icon::Rect) -> ScreenRect {
    ScreenRect {
        x: rect.position.x.round() as i32,
        y: rect.position.y.round() as i32,
        width: rect.size.width as i32,
        height: rect.size.height as i32,
    }
}

#[cfg(not(target_os = "macos"))]
pub async fn drag_pill(pill: &NativeWindow, _cx: &mut AsyncApp) {
    start_native_drag(pill);
}

#[cfg(target_os = "macos")]
pub async fn drag_pill(pill: &NativeWindow, cx: &mut AsyncApp) {
    let Some(drag) = PillDrag::begin(pill) else {
        return;
    };
    while drag.update(pill) {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(16))
            .await;
    }
}

pub fn pill_bounds(
    window: &NativeWindow,
    desired: Option<(i32, i32)>,
) -> (ScreenRect, ScreenRect, Option<(i32, i32)>) {
    let (screen, work) = monitor_bounds_for_window(Some(window), desired);
    // Windows permits taskbar overlap and repairs its stacking order. Keep the
    // whole pill in the usable frame on macOS, even when dropped onto the Dock.
    if cfg!(target_os = "macos") {
        let desired = desired
            .filter(|&(x, y)| screen.contains(x, y))
            .map(|(x, y)| {
                (
                    x.clamp(work.x, (work.right() - 1).max(work.x)),
                    y.clamp(work.y, (work.bottom() - 1).max(work.y)),
                )
            });
        (work, work, desired)
    } else {
        (screen, work, desired)
    }
}

// GPUI 0.2.2 reports keyboard activation as window hover on macOS. The
// floating NSPanels stay inactive, so use their actual frames instead.
pub fn window_hovered(window: &Window) -> bool {
    if cfg!(target_os = "macos") {
        native_window(window).as_ref().is_some_and(cursor_in_window)
    } else {
        window.is_window_hovered()
    }
}

// Install listeners during paint, without adding a hitbox or polling at idle.
// Repaint only on entry/exit so the view can check the current native frame.
pub fn hover_events(hovered: bool) -> impl gpui::IntoElement {
    use gpui::{canvas, DispatchPhase, MouseExitEvent, MouseMoveEvent, Styled};
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            if hovered {
                window.on_mouse_event(|_: &MouseExitEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture {
                        window.refresh();
                    }
                });
            } else {
                window.on_mouse_event(|_: &MouseMoveEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture {
                        window.refresh();
                    }
                });
            }
        },
    )
    .absolute()
    .size_full()
}
