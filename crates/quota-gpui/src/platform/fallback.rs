use super::ScreenRect;

pub type NativeWindow = isize;
pub struct SingleInstanceGuard;

pub fn acquire_single_instance() -> anyhow::Result<Option<SingleInstanceGuard>> {
    Ok(Some(SingleInstanceGuard))
}

pub fn configure_floating_window(_hwnd: &NativeWindow, _no_activate: bool) {}
pub fn set_window_rect(
    _hwnd: &NativeWindow,
    _rect: ScreenRect,
    _show: Option<bool>,
    _activate: bool,
) {
}
pub fn set_window_visible(_hwnd: &NativeWindow, _visible: bool, _activate: bool) {}
pub fn focus_window(_hwnd: &NativeWindow) {}
pub fn window_rect(_hwnd: &NativeWindow) -> Option<ScreenRect> {
    None
}
pub fn start_native_drag(_hwnd: &NativeWindow) {}
pub fn cursor_position() -> Option<(i32, i32)> {
    None
}
pub fn cursor_in_window(_hwnd: &NativeWindow) -> bool {
    false
}
pub fn popup_pill_menu(
    _menu: &tray_icon::menu::Menu,
    _tray: &tray_icon::TrayIcon,
    _pill: &NativeWindow,
) {
}
pub fn sync_cursor_hover(_hwnd: &NativeWindow) -> bool {
    false
}
pub fn monitor_bounds_for_window(
    _hwnd: Option<&NativeWindow>,
    _point: Option<(i32, i32)>,
) -> (ScreenRect, ScreenRect) {
    let r = ScreenRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    (r, r)
}
pub fn is_fullscreen_app_active() -> bool {
    false
}
pub fn confirm_unsaved_exit(reason: &str) -> bool {
    eprintln!("{reason}");
    true
}
pub fn send_alert_toast(_title: &str, _body: &str) -> anyhow::Result<()> {
    anyhow::bail!("当前平台不支持 Windows 通知")
}
pub fn sync_main_window_theme(_hwnd: &NativeWindow, _dark_titlebar: bool, _system: bool) {}
pub type MainPlacement = ();
pub fn main_placement(_hwnd: &NativeWindow) -> Option<MainPlacement> {
    None
}
pub fn restore_placement(_hwnd: &NativeWindow, _placement: MainPlacement) {}
pub fn set_main_window_rect(_hwnd: &NativeWindow, _rect: ScreenRect) {}
pub fn show_main_window(_hwnd: &NativeWindow) {}
pub fn hide_main_window(_hwnd: &NativeWindow) {}
pub fn is_autostart_enabled() -> anyhow::Result<bool> {
    Ok(false)
}
pub fn set_autostart_enabled(_enabled: bool) -> anyhow::Result<()> {
    Ok(())
}
