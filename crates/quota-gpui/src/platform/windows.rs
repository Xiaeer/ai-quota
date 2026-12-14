use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HWND, POINT, RECT,
};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, DeleteObject, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow,
    ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetActiveWindow, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_LBUTTON, VK_RBUTTON,
};
use windows_sys::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DefWindowProcW, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, IsIconic, PostMessageW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HTCAPTION, HWND_TOPMOST, ICONINFO, ICON_BIG,
    ICON_SMALL, SM_SWAPBUTTON, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA,
    WM_MOUSEMOVE, WM_NCLBUTTONDOWN, WM_NULL, WM_SETICON, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use super::ScreenRect;

pub struct SingleInstanceGuard(isize);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: handle was created by CreateMutexW.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
            }
        }
    }
}

pub type NativeWindow = isize;

pub fn acquire_single_instance() -> anyhow::Result<Option<SingleInstanceGuard>> {
    let name = r"Local\AIQuotaGpuiPrototype";
    let wide: Vec<u16> = OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide is NUL-terminated UTF-16.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: GetLastError immediately after CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(SingleInstanceGuard(handle as isize)))
}

fn apply_rounded_corners(hwnd: HWND) {
    let pref = DWMWCP_ROUND;
    // SAFETY: passes a valid 4-byte enum value for DWMWA_WINDOW_CORNER_PREFERENCE (Win11+).
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&pref as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn configure_floating_window(&hwnd: &NativeWindow, no_activate: bool) {
    let hwnd = hwnd as HWND;
    // SAFETY: hwnd is a live top-level Win32 window created by GPUI.
    unsafe {
        // Convert GPUI's default overlapped PopUp window into a true borderless WS_POPUP so
        // DefWindowProcW produces zero non-client frame/titlebar insets (client == window rect).
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let next_style = (cur_style & WS_VISIBLE) | WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
        SetWindowLongPtrW(hwnd, GWL_STYLE, next_style as isize);

        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        ex |= (WS_EX_TOOLWINDOW | WS_EX_TOPMOST) as isize;
        if no_activate {
            ex |= WS_EX_NOACTIVATE as isize;
        } else {
            ex &= !(WS_EX_NOACTIVATE as isize);
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    if !no_activate {
        apply_rounded_corners(hwnd);
    }
}

pub fn set_window_rect(&hwnd: &NativeWindow, rect: ScreenRect, show: Option<bool>, activate: bool) {
    let previous = window_rect(&hwnd);
    let hwnd = hwnd as HWND;
    // SAFETY: hwnd is a live top-level Win32 window.
    unsafe {
        let mut flags = if activate { 0 } else { SWP_NOACTIVATE };
        if let Some(previous) = previous {
            if previous.width == rect.width && previous.height == rect.height {
                flags |= SWP_NOSIZE;
            }
            if previous.x == rect.x && previous.y == rect.y {
                flags |= SWP_NOMOVE;
            }
        }
        match show {
            Some(true) => flags |= SWP_SHOWWINDOW,
            Some(false) => flags |= SWP_HIDEWINDOW | SWP_NOACTIVATE,
            None => {}
        }
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            flags,
        );
        match show {
            Some(true) => {
                ShowWindow(hwnd, if activate { SW_SHOW } else { SW_SHOWNA });
                if activate {
                    SetForegroundWindow(hwnd);
                    SetActiveWindow(hwnd);
                    SetFocus(hwnd);
                }
            }
            Some(false) => {
                ShowWindow(hwnd, SW_HIDE);
            }
            None => {}
        }
    }
}

pub fn focus_window(&hwnd: &NativeWindow) {
    let hwnd = hwnd as HWND;
    // SAFETY: hwnd is a live top-level Win32 window.
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        SetForegroundWindow(hwnd);
        SetActiveWindow(hwnd);
        SetFocus(hwnd);
    }
}

pub fn set_window_visible(&hwnd: &NativeWindow, visible: bool, activate: bool) {
    let hwnd = hwnd as HWND;
    // SAFETY: hwnd is a live top-level Win32 window.
    unsafe {
        if visible {
            ShowWindow(hwnd, if activate { SW_SHOW } else { SW_SHOWNA });
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | if activate { 0 } else { SWP_NOACTIVATE },
            );
            if activate {
                SetForegroundWindow(hwnd);
            }
        } else {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

pub fn window_rect(&hwnd: &NativeWindow) -> Option<ScreenRect> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: rect is initialized and writable.
    if unsafe { GetWindowRect(hwnd as HWND, &mut rect) } == 0 {
        return None;
    }
    Some(ScreenRect {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    })
}

pub fn start_native_drag(&hwnd: &NativeWindow) {
    // SAFETY: initiates standard Win32 non-client caption move loop directly via DefWindowProcW
    // so GPUI's WM_NCLBUTTONDOWN handler cannot swallow HTCAPTION.
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) == 0 {
            VK_LBUTTON
        } else {
            VK_RBUTTON
        };
        if GetAsyncKeyState(i32::from(button)) >= 0 {
            return;
        }
        let mut cursor = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut cursor) == 0 {
            return;
        }
        let lparam = (u32::from(cursor.x as u16) | (u32::from(cursor.y as u16) << 16)) as isize;
        ReleaseCapture();
        DefWindowProcW(hwnd as HWND, WM_NCLBUTTONDOWN, HTCAPTION as usize, lparam);
    }
}

pub fn cursor_position() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: pt is valid writable memory.
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return None;
    }
    Some((pt.x, pt.y))
}

pub fn cursor_in_window(&hwnd: &NativeWindow) -> bool {
    let Some(rect) = window_rect(&hwnd) else {
        return false;
    };
    let Some((x, y)) = cursor_position() else {
        return false;
    };
    rect.contains(x, y)
}

fn release_capture() {
    // SAFETY: releases any active Win32 mouse capture on the current thread.
    unsafe {
        let _ = ReleaseCapture();
    }
}

fn post_null_message(hwnd: isize) {
    // SAFETY: recommended by Win32 TrackPopupMenu documentation after closing a popup menu.
    unsafe {
        let _ = PostMessageW(hwnd as HWND, WM_NULL, 0, 0);
    }
}

fn rearm_mouse_leave_tracking(hwnd: isize) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd as HWND,
        dwHoverTime: 0,
    };
    // SAFETY: re-arms Win32 WM_MOUSELEAVE tracking after modal drag/menu loops.
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// Synchronizes GPUI's window hover state & Win32 `TME_LEAVE` after a modal drag or popup menu
/// loop (which swallows `WM_LBUTTONUP` and can leave `window.is_window_hovered()` stale even
/// while the cursor rests inside the window). Must be called with no GPUI `AppCell` borrow.
pub fn sync_cursor_hover(&hwnd: &NativeWindow) -> bool {
    let inside = cursor_in_window(&hwnd);
    if inside {
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: hwnd is a valid top-level window and no AppCell borrow is held.
        unsafe {
            if GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd as HWND, &mut pt) != 0 {
                let lparam = (u32::from(pt.x as u16) | (u32::from(pt.y as u16) << 16)) as isize;
                let _ = SendMessageW(hwnd as HWND, WM_MOUSEMOVE, 0, lparam);
            }
        }
    }
    rearm_mouse_leave_tracking(hwnd);
    inside
}

pub fn monitor_bounds_for_window(
    hwnd: Option<&NativeWindow>,
    point: Option<(i32, i32)>,
) -> (ScreenRect, ScreenRect) {
    // SAFETY: Win32 monitor query APIs with valid MONITORINFO struct.
    unsafe {
        let hmon = if let Some((x, y)) = point {
            MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)
        } else if let Some(&h) = hwnd {
            MonitorFromWindow(h as HWND, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dwFlags: 0,
        };
        let _ = GetMonitorInfoW(hmon, &mut info);
        let screen = ScreenRect {
            x: info.rcMonitor.left,
            y: info.rcMonitor.top,
            width: info.rcMonitor.right - info.rcMonitor.left,
            height: info.rcMonitor.bottom - info.rcMonitor.top,
        };
        let work = ScreenRect {
            x: info.rcWork.left,
            y: info.rcWork.top,
            width: info.rcWork.right - info.rcWork.left,
            height: info.rcWork.bottom - info.rcWork.top,
        };
        (screen, work)
    }
}

pub fn is_fullscreen_app_active() -> bool {
    let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
    // SAFETY: writes a single aligned enum value.
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    hr == 0
        && matches!(
            state,
            QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
        )
}

pub fn confirm_unsaved_exit(reason: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST, MB_YESNO,
    };
    let text: Vec<_> = format!("{reason}\n\n退出可能会丢失最近的设置。仍要退出吗？\0")
        .encode_utf16()
        .collect();
    let title: Vec<_> = "AI Quota · 设置尚未保存\0".encode_utf16().collect();
    // SAFETY: both UTF-16 strings are NUL-terminated and live until the dialog closes.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST,
        ) == IDYES
    }
}

pub fn send_alert_toast(title: &str, body: &str) -> anyhow::Result<()> {
    use tauri_winrt_notification::Toast;
    Toast::new(Toast::POWERSHELL_APP_ID)
        .title(title)
        .text1(body)
        .show()
        .map_err(|err| anyhow::anyhow!("系统通知投递失败: {err}"))
}

pub fn sync_main_window_theme(&hwnd: &NativeWindow, dark_titlebar: bool, _system: bool) {
    let dark: i32 = i32::from(dark_titlebar);
    // SAFETY: passes a valid 4-byte BOOL for DWMWA_USE_IMMERSIVE_DARK_MODE (Win10 20H1+ / Win11).
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd as HWND,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn apply_main_window_icon(&hwnd: &NativeWindow, png_bytes: &[u8]) {
    static APP_HICON: OnceLock<isize> = OnceLock::new();
    let hicon = *APP_HICON.get_or_init(|| create_hicon_from_png(png_bytes).unwrap_or(0));
    if hicon == 0 {
        return;
    }
    // SAFETY: hicon is a process-lifetime HICON created by CreateIconIndirect.
    unsafe {
        let _ = SendMessageW(hwnd as HWND, WM_SETICON, ICON_SMALL as usize, hicon);
        let _ = SendMessageW(hwnd as HWND, WM_SETICON, ICON_BIG as usize, hicon);
    }
}

fn create_hicon_from_png(png_bytes: &[u8]) -> Option<isize> {
    let img = image::load_from_memory(png_bytes).ok()?.to_rgba8();
    let resized = if img.width() != 32 || img.height() != 32 {
        image::imageops::resize(&img, 32, 32, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let (w, h) = (resized.width() as i32, resized.height() as i32);
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for px in resized.pixels() {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }
    let mask_stride = ((w + 15) / 16) * 2;
    let mask = vec![0u8; (mask_stride * h) as usize];
    // SAFETY: buffers match exact dimensions & bit depth; bitmaps are freed right after CreateIconIndirect.
    unsafe {
        let hbm_color = CreateBitmap(w, h, 1, 32, bgra.as_ptr().cast());
        if hbm_color.is_null() {
            return None;
        }
        let hbm_mask = CreateBitmap(w, h, 1, 1, mask.as_ptr().cast());
        if hbm_mask.is_null() {
            DeleteObject(hbm_color);
            return None;
        }
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(hbm_color);
        DeleteObject(hbm_mask);
        if icon.is_null() {
            None
        } else {
            Some(icon as isize)
        }
    }
}

pub type MainPlacement = windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT;

pub fn main_placement(&hwnd: &NativeWindow) -> Option<MainPlacement> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowPlacement;
    // SAFETY: WINDOWPLACEMENT contains only integers, POINT and RECT fields.
    let mut placement: MainPlacement = unsafe { std::mem::zeroed() };
    placement.length = std::mem::size_of::<MainPlacement>() as u32;
    // SAFETY: the window still exists and placement has the required size.
    (unsafe { GetWindowPlacement(hwnd as HWND, &mut placement) } != 0).then_some(placement)
}

pub fn restore_placement(&hwnd: &NativeWindow, mut placement: MainPlacement) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, WPF_RESTORETOMAXIMIZED,
    };
    // Use workspace coordinates throughout. Windows also corrects placements
    // that would be off-screen after a monitor is removed.
    let maximize = placement.showCmd == SW_SHOWMAXIMIZED as u32
        || placement.flags & WPF_RESTORETOMAXIMIZED != 0;
    placement.showCmd = if maximize {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOWNORMAL
    } as u32;
    placement.flags = 0;
    // SAFETY: placement was read from our previous main window.
    unsafe {
        SetWindowPlacement(hwnd as HWND, &placement);
    }
}

pub fn set_main_window_rect(&hwnd: &NativeWindow, rect: ScreenRect) {
    // SAFETY: positions normal top-level window without forcing TOPMOST.
    unsafe {
        SetWindowPos(
            hwnd as HWND,
            std::ptr::null_mut(),
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub fn show_main_window(&hwnd: &NativeWindow) {
    let hwnd = hwnd as HWND;
    // SAFETY: shows/restores normal top-level window and brings it to foreground.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        // A launcher can specify SW_HIDE for the first ShowWindow call.
        // Opening the main panel is an explicit user action.
        if windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) == 0 {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
        SetActiveWindow(hwnd);
        SetFocus(hwnd);
    }
}

pub fn hide_main_window(&hwnd: &NativeWindow) {
    // SAFETY: hides top-level window.
    unsafe {
        ShowWindow(hwnd as HWND, SW_HIDE);
    }
}

const AUTOSTART_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const AUTOSTART_VALUE_NAME: &str = "AI Quota";

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn is_autostart_enabled() -> anyhow::Result<bool> {
    let subkey = to_wide_nul(AUTOSTART_SUBKEY);
    let name = to_wide_nul(AUTOSTART_VALUE_NAME);
    let mut hkey: HKEY = std::ptr::null_mut();
    // SAFETY: opens HKCU Run key read-only and queries whether our value exists.
    unsafe {
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey);
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if status != ERROR_SUCCESS {
            anyhow::bail!("读取开机自启注册表失败 (code={status})");
        }
        let mut value_type: u32 = 0;
        let mut size: u32 = 0;
        let q = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut size,
        );
        RegCloseKey(hkey);
        if q == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else if q == ERROR_SUCCESS {
            Ok(size > 2)
        } else {
            anyhow::bail!("查询开机自启键值失败 (code={q})")
        }
    }
}

pub fn set_autostart_enabled(enabled: bool) -> anyhow::Result<()> {
    let subkey = to_wide_nul(AUTOSTART_SUBKEY);
    let name = to_wide_nul(AUTOSTART_VALUE_NAME);
    let mut hkey: HKEY = std::ptr::null_mut();
    // SAFETY: opens HKCU Run key for writing and sets/deletes our quoted executable path.
    unsafe {
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status != ERROR_SUCCESS {
            anyhow::bail!("打开开机自启注册表失败 (code={status})");
        }
        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|err| anyhow::anyhow!("获取程序路径失败: {err}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let data = to_wide_nul(&quoted);
            let byte_len = (data.len() * std::mem::size_of::<u16>()) as u32;
            let s = RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                byte_len,
            );
            if s == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(anyhow::anyhow!("写入开机自启注册表失败 (code={s})"))
            }
        } else {
            let s = RegDeleteValueW(hkey, name.as_ptr());
            if s == ERROR_SUCCESS || s == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(anyhow::anyhow!("删除开机自启注册表失败 (code={s})"))
            }
        };
        RegCloseKey(hkey);
        res
    }
}

#[path = "../../../windows_taskbar.rs"]
mod taskbar;

pub fn watch_pill(&hwnd: &NativeWindow) -> Option<gpui::Subscription> {
    if let Err(err) = taskbar::watch_foreground(hwnd as _) {
        crate::log_error(&format!("无法监听前台窗口切换，{err}"));
        return None;
    }
    Some(gpui::Subscription::new(move || {
        taskbar::stop_watching_foreground(hwnd as _);
    }))
}

pub fn sync_pill_order(&hwnd: &NativeWindow) {
    taskbar::sync_pill_order(hwnd as _);
}

pub fn restore_pill_order(&hwnd: &NativeWindow) {
    taskbar::restore_order(hwnd as _);
}

pub fn popup_pill_menu(
    menu: &tray_icon::menu::Menu,
    tray: &tray_icon::TrayIcon,
    _pill: &NativeWindow,
) {
    use tray_icon::menu::ContextMenu;
    release_capture();
    // The tray owns an activatable window even when the quick view is closed.
    let hwnd = tray.window_handle() as isize;
    // SAFETY: the tray is alive for the duration of this synchronous call.
    let selected = unsafe { menu.show_context_menu_for_hwnd(hwnd, None) };
    crate::log_info(&format!("pill context menu finished selected={selected}"));
    post_null_message(hwnd);
}
