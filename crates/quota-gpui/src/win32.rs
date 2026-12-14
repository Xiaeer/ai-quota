use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub const PILL_WIDTH_QUOTA: f32 = 224.0;
pub const PILL_WIDTH_TPS: f32 = 286.0;
pub const PILL_HEIGHT: f32 = 36.0;
pub const PILL_DOCK_WIDTH: f32 = 6.0;
pub const POPOVER_WIDTH: f32 = 472.0;
pub const POPOVER_MIN_HEIGHT: f32 = 220.0;
pub const POPOVER_DEFAULT_HEIGHT: f32 = 640.0;
pub const POPOVER_MAX_HEIGHT: f32 = 740.0;
pub const MAIN_PANEL_DEFAULT_WIDTH: f32 = 1220.0;
pub const MAIN_PANEL_DEFAULT_HEIGHT: f32 = 820.0;
pub const MAIN_PANEL_MIN_WIDTH: f32 = 920.0;
pub const MAIN_PANEL_MIN_HEIGHT: f32 = 640.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ScreenRect {
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            x: left,
            y: top,
            width: (right - left).max(0),
            height: (bottom - top).max(0),
        }
    }

    pub fn right(self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub fn center_y(self) -> i32 {
        self.y + self.height / 2
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn overlap_area(self, other: Self) -> i64 {
        let w = i64::from((self.right().min(other.right()) - self.x.max(other.x)).max(0));
        let h = i64::from((self.bottom().min(other.bottom()) - self.y.max(other.y)).max(0));
        w * h
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PillPlacement {
    pub rect: ScreenRect,
    pub docked: bool,
}

#[derive(Clone, Copy, Debug)]
enum DockSide {
    Left,
    Right,
}

pub fn hwnd_from_window(window: &Window) -> Option<isize> {
    let handle = <Window as HasWindowHandle>::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

pub fn place_pill(
    screen: ScreenRect,
    work_area: ScreenRect,
    scale: f32,
    logical_size: (f32, f32),
    desired: Option<(i32, i32)>,
    auto_dock: bool,
    hovered: bool,
) -> PillPlacement {
    let desired = desired.filter(|&(x, y)| screen.contains(x, y));
    let area = if desired.is_some() { screen } else { work_area };
    let width = ((logical_size.0 * scale).round() as i32)
        .max(1)
        .min(area.width);
    let height = ((logical_size.1 * scale).round() as i32)
        .max(1)
        .min(area.height);
    let margin = (16.0 * scale).round() as i32;
    let (tx, ty) = desired.unwrap_or((
        area.right() - width - margin,
        area.bottom() - height - margin,
    ));
    let mut ex = tx.clamp(area.x, (area.right() - width).max(area.x));
    let ey = ty.clamp(area.y, (area.bottom() - height).max(area.y));

    let dock_area = if ex >= work_area.x && ex + width <= work_area.right() {
        work_area
    } else {
        area
    };
    let snap = (8.0 * scale).round() as i32;
    let dock = if !auto_dock || desired.is_none() {
        None
    } else if ex - dock_area.x <= snap {
        Some(DockSide::Left)
    } else if dock_area.right() - (ex + width) <= snap {
        Some(DockSide::Right)
    } else {
        None
    };

    if matches!(dock, Some(DockSide::Left)) {
        ex = dock_area.x;
    } else if matches!(dock, Some(DockSide::Right)) {
        ex = dock_area.right() - width;
    }

    let mut rect = ScreenRect {
        x: ex,
        y: ey,
        width,
        height,
    };
    let docked = !hovered && dock.is_some();
    if docked {
        let strip_w = ((PILL_DOCK_WIDTH * scale).round() as i32).max(4).min(width);
        rect.width = strip_w;
        if matches!(dock, Some(DockSide::Right)) {
            rect.x = dock_area.right() - strip_w;
        }
    }

    PillPlacement { rect, docked }
}

pub fn place_popover(
    work_area: ScreenRect,
    anchor: Option<ScreenRect>,
    pill: Option<ScreenRect>,
    scale: f32,
    logical_width: f32,
    logical_height: f32,
) -> ScreenRect {
    let margin = (8.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let inset_x = margin.min((work_area.width - 1).max(0) / 2);
    let inset_y = margin.min((work_area.height - 1).max(0) / 2);
    let area = ScreenRect::from_edges(
        work_area.x + inset_x,
        work_area.y + inset_y,
        work_area.right() - inset_x,
        work_area.bottom() - inset_y,
    );
    let width = ((logical_width * scale).round() as i32)
        .max(1)
        .min(area.width.max(1));
    let height = ((logical_height.clamp(POPOVER_MIN_HEIGHT, POPOVER_MAX_HEIGHT) * scale).round()
        as i32)
        .max(1)
        .min(area.height.max(1));

    let preferred = anchor
        .and_then(|a| place_anchored_popover(area, a, width, height, gap))
        .unwrap_or(ScreenRect {
            x: (area.right() - width).max(area.x),
            y: (area.bottom() - height).max(area.y),
            width,
            height,
        });

    // If a tray-anchored popover would cover the pill, re-anchor against the pill instead.
    if let Some(pill_rect) = pill
        && preferred.overlap_area(pill_rect) > 0
        && let Some(avoided) = place_anchored_popover(area, pill_rect, width, height, gap)
    {
        return avoided;
    }
    preferred
}

fn place_anchored_popover(
    area: ScreenRect,
    anchor: ScreenRect,
    width: i32,
    height: i32,
    gap: i32,
) -> Option<ScreenRect> {
    let left = area.x;
    let top = area.y;
    let right = area.right();
    let bottom = area.bottom();
    let above = anchor.y.saturating_sub(gap).clamp(top, bottom);
    let below = anchor.bottom().saturating_add(gap).clamp(top, bottom);
    let left_of = anchor.x.saturating_sub(gap).clamp(left, right);
    let right_of = anchor.right().saturating_add(gap).clamp(left, right);

    // Candidate non-overlapping regions in preference order: Above, Below, Left, Right.
    let candidates = [
        ScreenRect::from_edges(left, top, right, above),
        ScreenRect::from_edges(left, below, right, bottom),
        ScreenRect::from_edges(left, top, left_of, bottom),
        ScreenRect::from_edges(right_of, top, right, bottom),
    ];

    let (idx, bounds, fw, fh) = candidates
        .into_iter()
        .enumerate()
        .filter(|(_, b)| b.width > 0 && b.height > 0)
        .map(|(idx, b)| (idx, b, width.min(b.width), height.min(b.height)))
        .max_by_key(|(idx, _, fw, fh)| (*fw, *fh, std::cmp::Reverse(*idx)))?;

    let (ideal_x, ideal_y) = match idx {
        // Above / Below: horizontally centered on anchor, vertically flush with anchor edge.
        0 => (anchor.x + (anchor.width - fw) / 2, bounds.bottom() - fh),
        1 => (anchor.x + (anchor.width - fw) / 2, bounds.y),
        // Left / Right: horizontally flush beside anchor, vertically centered on anchor.
        2 => (bounds.right() - fw, anchor.center_y() - fh / 2),
        _ => (bounds.x, anchor.center_y() - fh / 2),
    };

    Some(ScreenRect {
        x: ideal_x.clamp(bounds.x, (bounds.right() - fw).max(bounds.x)),
        y: ideal_y.clamp(bounds.y, (bounds.bottom() - fh).max(bounds.y)),
        width: fw,
        height: fh,
    })
}

pub fn place_main_panel(work_area: ScreenRect, scale: f32) -> ScreenRect {
    let margin = (24.0 * scale).round() as i32;
    let avail_w = (work_area.width - margin * 2).max(320);
    let avail_h = (work_area.height - margin * 2).max(240);
    let target_w = ((MAIN_PANEL_DEFAULT_WIDTH * scale).round() as i32).min(avail_w);
    let target_h = ((MAIN_PANEL_DEFAULT_HEIGHT * scale).round() as i32).min(avail_h);
    let x = work_area.x + (work_area.width - target_w) / 2;
    let y = work_area.y + (work_area.height - target_h) / 2;
    ScreenRect {
        x: x.max(work_area.x),
        y: y.max(work_area.y),
        width: target_w,
        height: target_h,
    }
}

#[cfg(target_os = "windows")]
mod imp {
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
        SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY,
        QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DefWindowProcW, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW,
        GetWindowRect, IsIconic, PostMessageW, SendMessageW, SetForegroundWindow,
        SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HTCAPTION,
        HWND_TOPMOST, ICONINFO, ICON_BIG, ICON_SMALL, SM_SWAPBUTTON, SWP_FRAMECHANGED,
        SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
        SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA, WM_MOUSEMOVE, WM_NCLBUTTONDOWN, WM_NULL,
        WM_SETICON, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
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

    pub fn acquire_single_instance(name: &str) -> Option<SingleInstanceGuard> {
        let wide: Vec<u16> = OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide is NUL-terminated UTF-16.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: GetLastError immediately after CreateMutexW.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(handle);
            }
            return None;
        }
        Some(SingleInstanceGuard(handle as isize))
    }

    pub fn apply_rounded_corners(hwnd: isize) {
        let pref = DWMWCP_ROUND;
        // SAFETY: passes a valid 4-byte enum value for DWMWA_WINDOW_CORNER_PREFERENCE (Win11+).
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&pref as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    pub fn configure_floating_window(hwnd: isize, no_activate: bool) {
        let hwnd = hwnd as HWND;
        // SAFETY: hwnd is a live top-level Win32 window created by GPUI.
        unsafe {
            // Convert GPUI's default overlapped PopUp window into a true borderless WS_POPUP so
            // DefWindowProcW produces zero non-client frame/titlebar insets (client == window rect).
            let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let next_style =
                (cur_style & WS_VISIBLE) | WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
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
    }

    pub fn set_window_rect(hwnd: isize, rect: ScreenRect, show: Option<bool>, activate: bool) {
        let previous = window_rect(hwnd);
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

    pub fn focus_window(hwnd: isize) {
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

    pub fn set_window_visible(hwnd: isize, visible: bool, activate: bool) {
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

    pub fn window_rect(hwnd: isize) -> Option<ScreenRect> {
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

    pub fn start_native_drag(hwnd: isize) {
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

    pub fn cursor_in_window(hwnd: isize) -> bool {
        let Some(rect) = window_rect(hwnd) else {
            return false;
        };
        let Some((x, y)) = cursor_position() else {
            return false;
        };
        rect.contains(x, y)
    }

    pub fn release_capture() {
        // SAFETY: releases any active Win32 mouse capture on the current thread.
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    pub fn post_null_message(hwnd: isize) {
        // SAFETY: recommended by Win32 TrackPopupMenu documentation after closing a popup menu.
        unsafe {
            let _ = PostMessageW(hwnd as HWND, WM_NULL, 0, 0);
        }
    }

    pub fn rearm_mouse_leave_tracking(hwnd: isize) {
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
    pub fn sync_cursor_hover(hwnd: isize) -> bool {
        let inside = cursor_in_window(hwnd);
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
        hwnd: Option<isize>,
        point: Option<(i32, i32)>,
    ) -> (ScreenRect, ScreenRect) {
        // SAFETY: Win32 monitor query APIs with valid MONITORINFO struct.
        unsafe {
            let hmon = if let Some((x, y)) = point {
                MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)
            } else if let Some(h) = hwnd {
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

    pub fn send_alert_toast(alert: &quota_core::AlertEvent) -> anyhow::Result<()> {
        use tauri_winrt_notification::Toast;
        Toast::new(Toast::POWERSHELL_APP_ID)
            .title(&alert.title)
            .text1(&alert.body)
            .show()
            .map_err(|err| anyhow::anyhow!("系统通知投递失败: {err}"))
    }

    pub fn sync_main_window_theme(hwnd: isize, dark_titlebar: bool) {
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

    pub fn apply_main_window_icon(hwnd: isize, png_bytes: &[u8]) {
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

    pub fn main_placement(hwnd: isize) -> Option<MainPlacement> {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowPlacement;
        // SAFETY: WINDOWPLACEMENT contains only integers, POINT and RECT fields.
        let mut placement: MainPlacement = unsafe { std::mem::zeroed() };
        placement.length = std::mem::size_of::<MainPlacement>() as u32;
        // SAFETY: the window still exists and placement has the required size.
        (unsafe { GetWindowPlacement(hwnd as HWND, &mut placement) } != 0).then_some(placement)
    }

    pub fn restore_placement(hwnd: isize, mut placement: MainPlacement) {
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

    pub fn set_main_window_rect(hwnd: isize, rect: ScreenRect) {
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

    pub fn show_main_window(hwnd: isize) {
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

    pub fn hide_main_window(hwnd: isize) {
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
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::ScreenRect;

    pub struct SingleInstanceGuard;

    pub fn acquire_single_instance(_name: &str) -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }

    pub fn apply_rounded_corners(_hwnd: isize) {}
    pub fn configure_floating_window(_hwnd: isize, _no_activate: bool) {}
    pub fn set_window_rect(_hwnd: isize, _rect: ScreenRect, _show: Option<bool>, _activate: bool) {}
    pub fn set_window_visible(_hwnd: isize, _visible: bool, _activate: bool) {}
    pub fn focus_window(_hwnd: isize) {}
    pub fn window_rect(_hwnd: isize) -> Option<ScreenRect> {
        None
    }
    pub fn start_native_drag(_hwnd: isize) {}
    pub fn cursor_position() -> Option<(i32, i32)> {
        None
    }
    pub fn cursor_in_window(_hwnd: isize) -> bool {
        false
    }
    pub fn release_capture() {}
    pub fn post_null_message(_hwnd: isize) {}
    pub fn rearm_mouse_leave_tracking(_hwnd: isize) {}
    pub fn sync_cursor_hover(_hwnd: isize) -> bool {
        false
    }
    pub fn monitor_bounds_for_window(
        _hwnd: Option<isize>,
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
    pub fn send_alert_toast(_alert: &quota_core::AlertEvent) -> anyhow::Result<()> {
        anyhow::bail!("当前平台不支持 Windows 通知")
    }
    pub fn sync_main_window_theme(_hwnd: isize, _dark_titlebar: bool) {}
    pub fn apply_main_window_icon(_hwnd: isize, _png_bytes: &[u8]) {}
    pub type MainPlacement = ();
    pub fn main_placement(_hwnd: isize) -> Option<MainPlacement> {
        None
    }
    pub fn restore_placement(_hwnd: isize, _placement: MainPlacement) {}
    pub fn set_main_window_rect(_hwnd: isize, _rect: ScreenRect) {}
    pub fn show_main_window(_hwnd: isize) {}
    pub fn hide_main_window(_hwnd: isize) {}
    pub fn is_autostart_enabled() -> anyhow::Result<bool> {
        Ok(false)
    }
    pub fn set_autostart_enabled(_enabled: bool) -> anyhow::Result<()> {
        Ok(())
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_auto_docks_when_near_edge_and_expands_on_hover() {
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let idle = place_pill(
            screen,
            work,
            1.0,
            (224.0, 36.0),
            Some((1916, 400)),
            true,
            false,
        );
        assert!(idle.docked);
        assert_eq!(idle.rect.width, 6);
        assert_eq!(idle.rect.right(), 1920);

        let hovered = place_pill(
            screen,
            work,
            1.0,
            (224.0, 36.0),
            Some((1916, 400)),
            true,
            true,
        );
        assert!(!hovered.docked);
        assert_eq!(hovered.rect.width, 224);
        assert_eq!(hovered.rect.right(), 1920);
    }

    #[test]
    fn popover_stays_clamped_within_work_area() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let anchor = ScreenRect {
            x: 1700,
            y: 990,
            width: 220,
            height: 36,
        };
        let rect = place_popover(work, Some(anchor), Some(anchor), 1.0, 472.0, 560.0);
        assert!(rect.x >= work.x + 8);
        assert!(rect.right() <= work.right() - 8);
        assert!(rect.bottom() <= anchor.y);
        assert_eq!(rect.overlap_area(anchor), 0);
    }

    #[test]
    fn popover_places_beside_middle_pill_without_overlap() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        // Pill sitting in the middle of the screen where neither above nor below fits 660px.
        let mid_pill = ScreenRect {
            x: 840,
            y: 500,
            width: 224,
            height: 36,
        };
        let rect = place_popover(work, Some(mid_pill), Some(mid_pill), 1.0, 472.0, 660.0);
        assert_eq!(rect.overlap_area(mid_pill), 0);
        assert_eq!(rect.width, 472);
        assert_eq!(rect.height, 660);
        assert!(rect.right() <= mid_pill.x || rect.x >= mid_pill.right());

        // Pill near the left edge: must open to the right without overlapping.
        let left_pill = ScreenRect {
            x: 8,
            y: 500,
            width: 224,
            height: 36,
        };
        let rect_r = place_popover(work, Some(left_pill), Some(left_pill), 1.0, 472.0, 660.0);
        assert_eq!(rect_r.overlap_area(left_pill), 0);
        assert!(rect_r.x >= left_pill.right());
    }

    #[test]
    fn main_panel_centers_and_clamps_to_smaller_screens() {
        let small = ScreenRect {
            x: 0,
            y: 0,
            width: 1024,
            height: 700,
        };
        let rect = place_main_panel(small, 1.0);
        assert!(rect.width <= small.width - 48);
        assert!(rect.height <= small.height - 48);
        assert!(rect.x >= small.x && rect.right() <= small.right());
        assert!(rect.y >= small.y && rect.bottom() <= small.bottom());

        let wide = ScreenRect {
            x: 100,
            y: 50,
            width: 2560,
            height: 1400,
        };
        let rect_w = place_main_panel(wide, 1.0);
        assert_eq!(rect_w.width, MAIN_PANEL_DEFAULT_WIDTH as i32);
        assert_eq!(rect_w.height, MAIN_PANEL_DEFAULT_HEIGHT as i32);
        assert_eq!(rect_w.x, wide.x + (wide.width - rect_w.width) / 2);
        assert_eq!(rect_w.y, wide.y + (wide.height - rect_w.height) / 2);
    }
}
