//! AppKit uses points with an upward Y axis. The shared placement code uses
//! the top left of the primary screen as its origin, including across displays.
use std::ffi::c_void;
use std::fs::File;
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::Bool;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSApplicationPresentationOptions, NSEvent, NSScreen, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSBundle, NSError, NSPoint, NSRect, NSSize, NSString, NSUUID};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
    UNNotificationSound, UNUserNotificationCenter,
};
use tray_icon::menu::{ContextMenu, Menu};

use super::ScreenRect;

pub type NativeWindow = Retained<NSWindow>;
pub type MainPlacement = ScreenRect;

fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("AppKit must run on the GPUI main thread")
}

pub fn configure_application() {
    // GPUI sets Regular during applicationDidFinishLaunching, overriding LSUIElement.
    NSApplication::sharedApplication(main_thread())
        .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

pub fn acquire_single_instance() -> Result<Option<File>> {
    // macOS gives each user a private temporary directory. Keep the file and
    // release only the advisory lock on exit, even after an unclean shutdown.
    let path = std::env::temp_dir().join("ai-quota-gpui.lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// # Safety
/// The handle must point to a live AppKit NSView on the main thread.
pub unsafe fn window_from_view(view: NonNull<c_void>) -> Option<NativeWindow> {
    main_thread();
    // SAFETY: the GPUI WindowHandle borrow covers the message to NSView.
    // Retain the NSWindow itself so the view pointer never escapes this call.
    unsafe { view.cast::<NSView>().as_ref() }.window()
}

fn primary_height() -> f64 {
    NSScreen::screens(main_thread())
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height)
}

fn screen_rect(frame: NSRect, top: f64) -> ScreenRect {
    ScreenRect::from_edges(
        frame.origin.x.round() as i32,
        (top - frame.origin.y - frame.size.height).round() as i32,
        (frame.origin.x + frame.size.width).round() as i32,
        (top - frame.origin.y).round() as i32,
    )
}

fn appkit_frame(rect: ScreenRect, top: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(f64::from(rect.x), top - f64::from(rect.bottom())),
        NSSize::new(f64::from(rect.width), f64::from(rect.height)),
    )
}

fn screen_at(point: (i32, i32)) -> Option<Retained<NSScreen>> {
    let top = primary_height();
    NSScreen::screens(main_thread())
        .iter()
        .find(|s| screen_rect(s.frame(), top).contains(point.0, point.1))
}

pub fn monitor_bounds_for_window(
    window: Option<&NativeWindow>,
    point: Option<(i32, i32)>,
) -> (ScreenRect, ScreenRect) {
    let screen = point
        .and_then(screen_at)
        .or_else(|| window.and_then(|w| w.screen()))
        .or_else(|| NSScreen::screens(main_thread()).firstObject());
    let Some(screen) = screen else {
        // A display can be disconnected mid-transition, before AppKit has a replacement.
        let area = ScreenRect::from_edges(0, 0, 1280, 720);
        return (area, area);
    };
    let top = primary_height();
    (
        screen_rect(screen.frame(), top),
        screen_rect(screen.visibleFrame(), top),
    )
}

pub fn cursor_position() -> Option<(i32, i32)> {
    let mouse = NSEvent::mouseLocation();
    Some((
        mouse.x.floor() as i32,
        (primary_height() - mouse.y).floor() as i32,
    ))
}

pub fn tray_anchor(rect: tray_icon::Rect) -> ScreenRect {
    // tray-icon delivers physical pixels scaled by the clicked status item's monitor.
    let scale = cursor_position()
        .and_then(screen_at)
        .map_or(1.0, |s| s.backingScaleFactor());
    ScreenRect {
        x: (rect.position.x / scale).round() as i32,
        y: (rect.position.y / scale).round() as i32,
        width: (f64::from(rect.size.width) / scale).round() as i32,
        height: (f64::from(rect.size.height) / scale).round() as i32,
    }
}

pub fn configure_floating_window(window: &NativeWindow, pill: bool) {
    // GPUI creates an NSPanel for PopUp. Preserve its non-activating style and
    // tracking area, and remove the title bar from the small floating surfaces.
    window.setStyleMask(NSWindowStyleMask::NonactivatingPanel);
    window.setHidesOnDeactivate(false);
    window.setHasShadow(!pill);
    window.setMovable(false);
}

pub fn window_rect(window: &NativeWindow) -> Option<ScreenRect> {
    Some(screen_rect(window.frame(), primary_height()))
}

pub fn set_window_rect(
    window: &NativeWindow,
    rect: ScreenRect,
    show: Option<bool>,
    activate: bool,
) {
    if window_rect(window) != Some(rect) {
        window.setFrame_display(appkit_frame(rect, primary_height()), true);
    }
    if let Some(visible) = show {
        set_window_visible(window, visible, activate);
    }
}

pub fn set_window_visible(window: &NativeWindow, visible: bool, activate: bool) {
    if !visible {
        window.orderOut(None);
    } else if activate {
        focus_window(window);
    } else if !window.isVisible() {
        window.orderFrontRegardless();
    }
}

pub fn focus_window(window: &NativeWindow) {
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    window.makeKeyAndOrderFront(None);
}

pub fn pill_is_visible(window: &NativeWindow) -> bool {
    window.isVisible() && window.screen().is_some() && window.frame().size.width > 0.0
}

pub fn cursor_in_window(window: &NativeWindow) -> bool {
    window.isVisible()
        && !window.isMiniaturized()
        && window_rect(window)
            .zip(cursor_position())
            .is_some_and(|(frame, (x, y))| frame.contains(x, y))
}

pub use cursor_in_window as sync_cursor_hover;

pub struct PillDrag {
    origin: NSPoint,
    mouse: NSPoint,
}

impl PillDrag {
    pub fn begin(pill: &NativeWindow) -> Option<Self> {
        (NSEvent::pressedMouseButtons() & 1 != 0).then(|| Self {
            origin: pill.frame().origin,
            mouse: NSEvent::mouseLocation(),
        })
    }

    pub fn update(&self, pill: &NativeWindow) -> bool {
        let mouse = NSEvent::mouseLocation();
        let next = NSPoint::new(
            (self.origin.x + mouse.x - self.mouse.x).round(),
            (self.origin.y + mouse.y - self.mouse.y).round(),
        );
        if next != pill.frame().origin {
            pill.setFrameOrigin(next);
        }
        NSEvent::pressedMouseButtons() & 1 != 0
    }
}

pub fn popup_pill_menu(menu: &Menu, _tray: &tray_icon::TrayIcon, pill: &NativeWindow) {
    if let Some(view) = pill.contentView() {
        // SAFETY: the local retain keeps the NSView alive through menu tracking.
        unsafe { menu.show_context_menu_for_nsview(Retained::as_ptr(&view).cast(), None) };
    }
}

pub fn is_fullscreen_app_active() -> bool {
    NSApplication::sharedApplication(main_thread())
        .currentSystemPresentationOptions()
        .contains(NSApplicationPresentationOptions::FullScreen)
}

pub fn main_placement(window: &NativeWindow) -> Option<MainPlacement> {
    window_rect(window)
}

pub fn set_main_window_rect(window: &NativeWindow, rect: ScreenRect) {
    set_window_rect(window, rect, None, false);
}

pub fn restore_placement(window: &NativeWindow, mut rect: MainPlacement) {
    let (_, area) = monitor_bounds_for_window(Some(window), Some((rect.x, rect.y)));
    rect.width = rect.width.min(area.width);
    rect.height = rect.height.min(area.height);
    rect.x = rect.x.clamp(area.x, area.right() - rect.width);
    rect.y = rect.y.clamp(area.y, area.bottom() - rect.height);
    set_main_window_rect(window, rect);
}

pub fn show_main_window(window: &NativeWindow) {
    let app = NSApplication::sharedApplication(main_thread());
    if objc2::available!(macos = 14.0) {
        app.activate();
    } else {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
    focus_window(window);
}

pub fn hide_main_window(window: &NativeWindow) {
    window.orderOut(None);
}

pub fn sync_main_window_theme(window: &NativeWindow, dark: bool, system: bool) {
    if system {
        window.setAppearance(None);
        return;
    }
    // SAFETY: AppKit exports these immutable appearance names on macOS 10.14+.
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name);
    window.setAppearance(appearance.as_deref());
}

pub fn confirm_unsaved_exit(reason: &str) -> bool {
    let alert = NSAlert::new(main_thread());
    alert.setMessageText(&NSString::from_str("AI Quota · 设置尚未保存"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "{reason}\n\n退出可能会丢失最近的设置。仍要退出吗？"
    )));
    alert.addButtonWithTitle(&NSString::from_str("取消"));
    alert.addButtonWithTitle(&NSString::from_str("仍然退出"));
    alert.runModal() == NSAlertSecondButtonReturn
}

fn login_service() -> Result<Retained<SMAppService>> {
    ensure!(
        objc2::available!(macos = 13.0),
        "登录启动需要 macOS 13 或更高版本"
    );
    ensure!(
        NSBundle::mainBundle().bundleIdentifier().is_some(),
        "请从 AI Quota.app 设置登录启动"
    );
    // SAFETY: the version check above guards the introduction of SMAppService.
    Ok(unsafe { SMAppService::mainAppService() })
}

pub fn is_autostart_enabled() -> Result<bool> {
    let service = login_service()?;
    // SAFETY: the service is valid for the lifetime of this query.
    Ok(unsafe { service.status() } == SMAppServiceStatus::Enabled)
}

pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    let service = login_service()?;
    // SAFETY: all operations use the current, bundled app's own login service.
    unsafe {
        let status = service.status();
        if !enabled {
            if matches!(
                status,
                SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval
            ) {
                service
                    .unregisterAndReturnError()
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            return Ok(());
        }
        if status == SMAppServiceStatus::NotRegistered {
            service
                .registerAndReturnError()
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        match service.status() {
            SMAppServiceStatus::Enabled => Ok(()),
            SMAppServiceStatus::RequiresApproval => {
                bail!("请在系统设置的「通用 → 登录项」中允许 AI Quota")
            }
            _ => bail!("无法注册登录项，请确认已将 AI Quota.app 放入应用程序目录"),
        }
    }
}

// Called from the existing blocking notification worker. Never wait on the UI
// thread or mark an alert as delivered before the system has accepted it.
pub fn send_alert_toast(title: &str, body: &str) -> Result<()> {
    autoreleasepool(|_| {
        ensure!(
            NSBundle::mainBundle().bundleIdentifier().is_some(),
            "系统通知需要从 AI Quota.app 启动"
        );
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let (tx, rx) = mpsc::channel();
        let authorized = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            let _ = tx.send(granted.as_bool() && error.is_null());
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &authorized,
        );
        ensure!(
            rx.recv_timeout(Duration::from_secs(60))
                .context("等待系统通知授权超时")?,
            "AI Quota 未获系统通知权限"
        );

        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSUUID::new().UUIDString(),
            &content,
            None,
        );
        let (tx, rx) = mpsc::channel();
        let completed = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.send(error.is_null());
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&completed));
        ensure!(
            rx.recv_timeout(Duration::from_secs(10))
                .context("等待系统通知投递超时")?,
            "系统通知投递失败"
        );
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appkit_frames_round_trip_in_points_on_displays_above_and_left() {
        let top = 900.0;
        let frames = [
            (NSPoint::new(10.0, 840.0), (10, 24)),
            (NSPoint::new(-1200.0, 960.0), (-1200, -96)),
        ];
        for (origin, (x, y)) in frames {
            let frame = NSRect::new(origin, NSSize::new(224.0, 36.0));
            let rect = screen_rect(frame, top);
            assert_eq!(
                rect,
                ScreenRect {
                    x,
                    y,
                    width: 224,
                    height: 36
                }
            );
            assert_eq!(appkit_frame(rect, top), frame);
        }
    }
}
