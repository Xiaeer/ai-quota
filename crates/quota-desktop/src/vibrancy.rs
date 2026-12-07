use std::cmp::Reverse;

use anyhow::{anyhow, Result};
use tauri::{AppHandle, Monitor, PhysicalPosition, PhysicalSize, Rect, WebviewWindow};

pub const POPOVER_MAX_HEIGHT: u32 = 740;
const POPOVER_MIN_HEIGHT: u32 = 120;
const POPOVER_MARGIN: f64 = 8.0;
const DOCK_WIDTH: f64 = 6.0;
const DOCK_SNAP_DISTANCE: f64 = 8.0;

pub fn apply_popover_vibrancy(window: &WebviewWindow, is_light: bool) {
    #[cfg(target_os = "windows")]
    {
        let tint = if is_light {
            (248, 250, 252, 225)
        } else {
            (15, 17, 23, 215)
        };
        if window_vibrancy::apply_acrylic(window, Some(tint)).is_err() {
            let _ = window_vibrancy::apply_mica(window, Some(!is_light));
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (window, is_light);
}

pub fn is_fullscreen_app_active() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::{
            SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY,
            QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
        };
        let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
        // SAFETY: the API writes a single aligned enum value.
        let hr = unsafe { SHQueryUserNotificationState(&mut state) };
        hr == 0
            && matches!(
                state,
                QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
            )
    }
    #[cfg(not(target_os = "windows"))]
    false
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenRect {
    pub origin: PhysicalPosition<i32>,
    pub size: PhysicalSize<u32>,
}

impl ScreenRect {
    fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            origin: PhysicalPosition::new(left, top),
            size: PhysicalSize::new(right.abs_diff(left), bottom.abs_diff(top)),
        }
    }

    pub fn from_tray(rect: Rect) -> Self {
        Self {
            origin: rect.position.to_physical(1.0),
            size: rect.size.to_physical(1.0),
        }
    }

    pub fn from_window(window: &WebviewWindow) -> Result<Self> {
        Ok(Self {
            origin: window.outer_position()?,
            size: window.outer_size()?,
        })
    }

    fn from_monitor(monitor: &Monitor) -> Self {
        Self {
            origin: *monitor.position(),
            size: *monitor.size(),
        }
    }

    fn right(self) -> i32 {
        self.origin.x.saturating_add_unsigned(self.size.width)
    }

    fn bottom(self) -> i32 {
        self.origin.y.saturating_add_unsigned(self.size.height)
    }

    pub fn center(self) -> PhysicalPosition<i32> {
        PhysicalPosition::new(
            self.origin.x.saturating_add_unsigned(self.size.width / 2),
            self.origin.y.saturating_add_unsigned(self.size.height / 2),
        )
    }

    fn contains(self, point: PhysicalPosition<i32>) -> bool {
        point.x >= self.origin.x
            && point.x < self.right()
            && point.y >= self.origin.y
            && point.y < self.bottom()
    }

    fn overlap(self, other: Self) -> u64 {
        let width = i64::from(self.right().min(other.right()))
            - i64::from(self.origin.x.max(other.origin.x));
        let height = i64::from(self.bottom().min(other.bottom()))
            - i64::from(self.origin.y.max(other.origin.y));
        width.max(0) as u64 * height.max(0) as u64
    }
}

pub fn target_monitor(app: &AppHandle, reference: Option<ScreenRect>) -> Result<Monitor> {
    let monitors = app.available_monitors()?;
    if let Some(rect) = reference {
        if let Some((_, monitor)) = monitors
            .iter()
            .filter_map(|monitor| {
                let screen = ScreenRect::from_monitor(monitor);
                let area = screen.overlap(rect);
                (area > 0).then_some(((area, screen.contains(rect.center())), monitor))
            })
            .max_by_key(|(rank, _)| *rank)
        {
            return Ok(monitor.clone());
        }
    }
    app.primary_monitor()?
        .or_else(|| monitors.into_iter().next())
        .ok_or_else(|| anyhow!("找不到可用显示器"))
}

fn work_area(monitor: &Monitor) -> ScreenRect {
    let area = monitor.work_area();
    ScreenRect {
        origin: area.position,
        size: area.size,
    }
}

fn scaled(px: f64, scale: f64) -> u32 {
    (px * scale).round().max(1.0) as u32
}

fn clamp_position(
    area: ScreenRect,
    desired: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
) -> PhysicalPosition<i32> {
    PhysicalPosition::new(
        desired.x.clamp(
            area.origin.x,
            (area.right() - size.width as i32).max(area.origin.x),
        ),
        desired.y.clamp(
            area.origin.y,
            (area.bottom() - size.height as i32).max(area.origin.y),
        ),
    )
}

#[derive(Clone, Copy)]
enum DockSide {
    Left,
    Right,
}

pub struct PillPlacement {
    pub position: PhysicalPosition<i32>,
    pub size: PhysicalSize<u32>,
    pub expanded_position: PhysicalPosition<i32>,
}

#[derive(Clone, Copy)]
pub struct PillBounds {
    screen: ScreenRect,
    work_area: ScreenRect,
}

impl PillBounds {
    pub fn from_monitor(monitor: &Monitor) -> Self {
        Self {
            screen: ScreenRect::from_monitor(monitor),
            work_area: work_area(monitor),
        }
    }
}

pub fn place_pill(
    bounds: PillBounds,
    scale: f64,
    logical_size: (f64, f64),
    desired: Option<PhysicalPosition<i32>>,
    auto_dock: bool,
    hovered: bool,
) -> PillPlacement {
    let desired = desired.filter(|point| bounds.screen.contains(*point));
    let area = if desired.is_some() {
        bounds.screen
    } else {
        bounds.work_area
    };
    let size = PhysicalSize::new(
        scaled(logical_size.0, scale).min(area.size.width),
        scaled(logical_size.1, scale).min(area.size.height),
    );
    let target = desired.unwrap_or_else(|| {
        let margin = scaled(16.0, scale) as i32;
        PhysicalPosition::new(
            area.right() - size.width as i32 - margin,
            area.bottom() - size.height as i32 - margin,
        )
    });
    let mut expanded = clamp_position(area, target, size);
    // A side taskbar can give the work area its own left or right dock edge.
    let dock_area = if expanded.x >= bounds.work_area.origin.x
        && expanded.x + size.width as i32 <= bounds.work_area.right()
    {
        bounds.work_area
    } else {
        area
    };
    let snap = scaled(DOCK_SNAP_DISTANCE, scale) as i32;
    let dock = if !auto_dock || desired.is_none() {
        None
    } else if expanded.x - dock_area.origin.x <= snap {
        Some(DockSide::Left)
    } else if dock_area.right() - (expanded.x + size.width as i32) <= snap {
        Some(DockSide::Right)
    } else {
        None
    };
    if matches!(dock, Some(DockSide::Left)) {
        expanded.x = dock_area.origin.x;
    }
    if matches!(dock, Some(DockSide::Right)) {
        expanded.x = dock_area.right() - size.width as i32;
    }
    let mut placement = PillPlacement {
        position: expanded,
        size,
        expanded_position: expanded,
    };
    if !hovered && dock.is_some() {
        placement.size.width = scaled(DOCK_WIDTH, scale).min(size.width);
        if matches!(dock, Some(DockSide::Right)) {
            placement.position.x = dock_area.right() - placement.size.width as i32;
        }
    }
    placement
}

pub fn place_pill_after_drag(
    bounds: PillBounds,
    scale: f64,
    logical_size: (f64, f64),
    observed: ScreenRect,
    auto_dock: bool,
    cursor: Option<PhysicalPosition<i32>>,
    last_hovered: bool,
) -> (PillPlacement, bool) {
    let screen = bounds.screen;
    let desired = (screen.overlap(observed) > 0).then_some(PhysicalPosition::new(
        observed.origin.x.max(screen.origin.x),
        observed.origin.y.max(screen.origin.y),
    ));
    let place = |hovered| place_pill(bounds, scale, logical_size, desired, auto_dock, hovered);
    let expanded = place(true);
    let rect = ScreenRect {
        origin: expanded.position,
        size: expanded.size,
    };
    let hovered = cursor.map_or(last_hovered, |point| rect.contains(point));
    (if hovered { expanded } else { place(false) }, hovered)
}

pub fn position_popover(
    app: &AppHandle,
    popover: &WebviewWindow,
    anchor: Option<ScreenRect>,
    pill: Option<ScreenRect>,
    logical_width: f64,
    content_height: u32,
) -> Result<()> {
    let monitor = target_monitor(app, anchor)?;
    let full_area = work_area(&monitor);
    let scale = monitor.scale_factor();
    let margin = scaled(POPOVER_MARGIN, scale);
    let inset_x = margin.min(full_area.size.width.saturating_sub(1) / 2);
    let inset_y = margin.min(full_area.size.height.saturating_sub(1) / 2);
    let area = ScreenRect {
        origin: PhysicalPosition::new(
            full_area.origin.x + inset_x as i32,
            full_area.origin.y + inset_y as i32,
        ),
        size: PhysicalSize::new(
            full_area.size.width - 2 * inset_x,
            full_area.size.height - 2 * inset_y,
        ),
    };
    let size = PhysicalSize::new(
        scaled(logical_width, scale).min(area.size.width),
        scaled(
            content_height.clamp(POPOVER_MIN_HEIGHT, POPOVER_MAX_HEIGHT) as f64,
            scale,
        )
        .min(area.size.height),
    );
    let placement = place_popover(area, anchor, pill, size, margin as i32);
    apply_rect(popover, placement.origin, placement.size)
}

fn place_popover(
    area: ScreenRect,
    anchor: Option<ScreenRect>,
    pill: Option<ScreenRect>,
    size: PhysicalSize<u32>,
    gap: i32,
) -> ScreenRect {
    let preferred = anchor
        .and_then(|anchor| place_anchored_popover(area, anchor, size, gap))
        .unwrap_or(ScreenRect {
            origin: PhysicalPosition::new(
                area.right().saturating_sub_unsigned(size.width),
                area.bottom().saturating_sub_unsigned(size.height),
            ),
            size,
        });
    // A quick view opened from the tray can also cover the capsule.
    pill.filter(|pill| preferred.overlap(*pill) > 0)
        .and_then(|pill| place_anchored_popover(area, pill, size, gap))
        .unwrap_or(preferred)
}

fn place_anchored_popover(
    area: ScreenRect,
    anchor: ScreenRect,
    size: PhysicalSize<u32>,
    gap: i32,
) -> Option<ScreenRect> {
    let (left, top) = (area.origin.x, area.origin.y);
    let (right, bottom) = (area.right(), area.bottom());
    let above = anchor.origin.y.saturating_sub(gap).clamp(top, bottom);
    let below = anchor.bottom().saturating_add(gap).clamp(top, bottom);
    let left_of_anchor = anchor.origin.x.saturating_sub(gap).clamp(left, right);
    let right_of_anchor = anchor.right().saturating_add(gap).clamp(left, right);
    let available = [
        ScreenRect::from_edges(left, top, right, above),
        ScreenRect::from_edges(left, below, right, bottom),
        ScreenRect::from_edges(left, top, left_of_anchor, bottom),
        ScreenRect::from_edges(right_of_anchor, top, right, bottom),
    ];
    // Keep the full width when possible so the quick view can scroll within a shorter window.
    let (_, bounds, size) = available
        .into_iter()
        .enumerate()
        .filter(|(_, bounds)| bounds.size.width > 0 && bounds.size.height > 0)
        .map(|(index, bounds)| {
            let size = PhysicalSize::new(
                size.width.min(bounds.size.width),
                size.height.min(bounds.size.height),
            );
            (index, bounds, size)
        })
        .max_by_key(|(index, _, size)| (size.width, size.height, Reverse(*index)))?;
    let desired = PhysicalPosition::new(
        anchor.right().saturating_sub_unsigned(size.width),
        anchor.center().y.saturating_sub_unsigned(size.height / 2),
    );
    Some(ScreenRect {
        origin: clamp_position(bounds, desired, size),
        size,
    })
}

pub fn apply_rect(
    window: &WebviewWindow,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
) -> Result<()> {
    if window.outer_position()? == position && window.outer_size()? == size {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };
        let hwnd = window.hwnd()?.0;
        // Moving and resizing together preserves hover when a right-hand strip expands inward.
        let applied = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                position.x,
                position.y,
                size.width as i32,
                size.height as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
        if applied == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        window.set_size(size)?;
        window.set_position(position)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn start_pill_move(window: &WebviewWindow) -> Result<()> {
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, PostMessageW, HTCAPTION, SM_SWAPBUTTON, WM_NCLBUTTONDOWN,
    };

    let handle = window.hwnd()?.0 as usize;
    window.run_on_main_thread(move || {
        // Check the button on the owner thread because it may have been released in transit.
        // SAFETY: these queries take a system metric and a virtual-key code.
        let button = match unsafe { GetSystemMetrics(SM_SWAPBUTTON) } {
            0 => VK_LBUTTON,
            _ => VK_RBUTTON,
        };
        if unsafe { GetAsyncKeyState(i32::from(button)) } >= 0 {
            return;
        }
        let mut cursor = POINT { x: 0, y: 0 };
        // SAFETY: the output is a writable POINT and capture is released on the owner thread.
        unsafe {
            if GetCursorPos(&mut cursor) != 0 {
                ReleaseCapture();
                let coordinates = u32::from(cursor.x as u16) | (u32::from(cursor.y as u16) << 16);
                // Track only moves acknowledged by WM_ENTERSIZEMOVE. A rejected request
                // may never produce the exit message used to clear Tao's drag flag.
                PostMessageW(
                    handle as HWND,
                    WM_NCLBUTTONDOWN,
                    HTCAPTION as usize,
                    coordinates as isize,
                );
            }
        }
    })?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn start_pill_move(window: &WebviewWindow) -> Result<()> {
    Ok(window.start_dragging()?)
}

#[cfg(target_os = "windows")]
pub fn install_pill_window_handlers(window: &WebviewWindow) -> Result<()> {
    use tauri::{CursorIcon, Manager};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY,
    };

    unsafe extern "system" fn move_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        let app = data as *mut AppHandle;
        match msg {
            WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
                // SAFETY: the subclass owns a live boxed handle until WM_NCDESTROY.
                let app = unsafe { &*app };
                if let Some(state) = app.try_state::<crate::desktop::AppState>() {
                    let dragging = msg == WM_ENTERSIZEMOVE;
                    if let Some(pill) = app.get_webview_window("pill") {
                        let icon = if dragging {
                            CursorIcon::Move
                        } else {
                            CursorIcon::Default
                        };
                        if let Err(err) = pill.set_cursor_icon(icon) {
                            eprintln!("无法设置悬浮胶囊光标: {err}");
                        }
                    }
                    if dragging {
                        state
                            .pill_dragging
                            .store(true, std::sync::atomic::Ordering::Release);
                        crate::windows::run(app, crate::windows::suspend_pill_drag_preview);
                    } else {
                        crate::windows::run(app, crate::windows::finish_pill_drag);
                    }
                }
            }
            WM_NCDESTROY => {
                crate::taskbar::stop_watching_foreground(hwnd);
                // SAFETY: this callback was installed once for this HWND and owns the pointer.
                unsafe {
                    RemoveWindowSubclass(hwnd, Some(move_proc), id);
                    drop(Box::from_raw(app));
                }
            }
            _ => {}
        }
        // SAFETY: forward the unchanged arguments on the window's owner thread.
        unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
    }

    let handle = window.hwnd()?.0 as usize;
    let app = window.app_handle().clone();
    window.run_on_main_thread(move || {
        let data = Box::into_raw(Box::new(app));
        // SAFETY: installation runs on the owner thread; WM_NCDESTROY frees data.
        if unsafe { SetWindowSubclass(handle as HWND, Some(move_proc), 1, data as usize) } == 0 {
            // SAFETY: installation failed, so this code still owns the allocation.
            unsafe { drop(Box::from_raw(data)) };
            eprintln!("无法监听悬浮胶囊的拖动结束事件");
        } else if let Err(error) = crate::taskbar::watch_foreground(handle as HWND) {
            eprintln!("无法监听前台窗口切换: {error}");
        }
    })?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn install_pill_window_handlers(window: &WebviewWindow) -> Result<()> {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    use tauri::WindowEvent;

    let sequence = Arc::new(AtomicU64::new(0));
    let app = window.app_handle().clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Moved(_)) {
            let sequence = Arc::clone(&sequence);
            let generation = sequence.fetch_add(1, Ordering::Relaxed) + 1;
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                if sequence.load(Ordering::Relaxed) == generation {
                    crate::windows::run(&app, crate::windows::finish_pill_drag);
                }
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tall_popover_fits_beside_capsules_on_either_edge() {
        let area = ScreenRect::from_edges(-1912, 8, -8, 1032);
        let size = PhysicalSize::new(472, 740);
        for (pill_x, popover_x) in [(-232, -712), (-1912, -1680)] {
            let pill = ScreenRect::from_edges(pill_x, 500, pill_x + 224, 536);
            let popover = place_popover(area, Some(pill), Some(pill), size, 8);
            assert_eq!(popover.origin.x, popover_x);
            assert_eq!(popover.size, size);
            assert_eq!(popover.overlap(pill), 0);
            assert_eq!(popover.overlap(area), u64::from(size.width * size.height));
        }
    }

    #[test]
    fn popover_prefers_above_then_below_when_it_fits_vertically() {
        let area = ScreenRect::from_edges(8, 8, 1912, 1032);
        let size = PhysicalSize::new(472, 460);
        for (pill_y, popover_y) in [(500, 32), (80, 124)] {
            let pill = ScreenRect::from_edges(1688, pill_y, 1912, pill_y + 36);
            let popover = place_popover(area, Some(pill), Some(pill), size, 8);
            assert_eq!(popover.origin, PhysicalPosition::new(1440, popover_y));
            assert_eq!(popover.size, size);
        }
    }

    #[test]
    fn popover_keeps_its_width_and_reduces_height_on_a_small_work_area() {
        let area = ScreenRect::from_edges(8, 8, 632, 392);
        let pill = ScreenRect::from_edges(208, 180, 432, 216);
        let popover = place_popover(area, Some(pill), Some(pill), PhysicalSize::new(472, 384), 8);
        assert_eq!(popover.origin, PhysicalPosition::new(8, 224));
        assert_eq!(popover.size, PhysicalSize::new(472, 168));
        assert_eq!(popover.overlap(pill), 0);
    }

    #[test]
    fn tray_popover_repositions_if_it_would_cover_the_capsule() {
        let area = ScreenRect::from_edges(8, 8, 1912, 1032);
        let tray = ScreenRect::from_edges(1850, 1040, 1874, 1064);
        let pill = ScreenRect::from_edges(1672, 976, 1896, 1012);
        let size = PhysicalSize::new(472, 460);
        let preferred = place_popover(area, Some(tray), None, size, 8);
        assert!(preferred.overlap(pill) > 0);
        let popover = place_popover(area, Some(tray), Some(pill), size, 8);
        assert_eq!(popover.origin, PhysicalPosition::new(1424, 508));
        assert_eq!(popover.size, size);
        assert_eq!(popover.overlap(pill), 0);
    }

    #[test]
    fn pill_right_dock_keeps_a_six_logical_pixel_strip_and_expands_inward() {
        let screen = ScreenRect {
            origin: PhysicalPosition::new(-1920, 0),
            size: PhysicalSize::new(1920, 1000),
        };
        let bounds = PillBounds {
            screen,
            work_area: ScreenRect {
                size: PhysicalSize::new(1850, 1000),
                ..screen
            },
        };
        for (x, right_edge) in [(-365, -70), (-295, 0)] {
            let wanted = Some(PhysicalPosition::new(x, 967));
            let collapsed = place_pill(bounds, 1.5, (196.0, 32.0), wanted, true, false);
            assert_eq!(collapsed.size, PhysicalSize::new(9, 48));
            assert_eq!(
                collapsed.position,
                PhysicalPosition::new(right_edge - 9, 952)
            );
            let expanded = place_pill(
                bounds,
                1.5,
                (196.0, 32.0),
                Some(collapsed.expanded_position),
                true,
                true,
            );
            assert_eq!(
                expanded.position,
                PhysicalPosition::new(right_edge - 294, 952)
            );
            assert_eq!(expanded.size, PhysicalSize::new(294, 48));
        }
    }

    #[test]
    fn pill_drop_keeps_the_capsule_expanded_under_the_cursor() {
        let area = ScreenRect {
            origin: PhysicalPosition::new(-1920, 0),
            size: PhysicalSize::new(1920, 1000),
        };
        let bounds = PillBounds {
            screen: area,
            work_area: area,
        };
        let observed = ScreenRect {
            origin: PhysicalPosition::new(-295, 500),
            size: PhysicalSize::new(294, 48),
        };
        let place = |cursor| {
            place_pill_after_drag(bounds, 1.5, (196.0, 32.0), observed, true, cursor, true)
        };

        let (expanded, hovered) = place(Some(PhysicalPosition::new(-150, 520)));
        assert!(hovered);
        assert_eq!(expanded.position, PhysicalPosition::new(-294, 500));
        assert_eq!(expanded.size.width, 294);

        let (collapsed, hovered) = place(Some(PhysicalPosition::new(-295, 520)));
        assert!(!hovered);
        assert_eq!(collapsed.expanded_position, expanded.position);
        assert_eq!(collapsed.position, PhysicalPosition::new(-9, 500));
        assert_eq!(collapsed.size.width, 9);

        let (retained, hovered) = place(None);
        assert!(hovered);
        assert_eq!(retained.position, expanded.position);
        assert_eq!(retained.size, expanded.size);
    }

    #[test]
    fn pill_drop_in_taskbar_stays_on_screen_and_restores_at_the_same_position() {
        let screen = ScreenRect {
            origin: PhysicalPosition::new(-1920, -1080),
            size: PhysicalSize::new(1920, 1080),
        };
        let bounds = PillBounds {
            screen,
            work_area: ScreenRect {
                size: PhysicalSize::new(1920, 1008),
                ..screen
            },
        };
        let observed = ScreenRect {
            origin: PhysicalPosition::new(-800, -8),
            size: PhysicalSize::new(336, 54),
        };
        let (dropped, hovered) = place_pill_after_drag(
            bounds,
            1.5,
            (224.0, 36.0),
            observed,
            true,
            Some(PhysicalPosition::new(-632, -3)),
            false,
        );
        assert!(hovered);
        assert_eq!(dropped.position, PhysicalPosition::new(-800, -54));
        assert_eq!(dropped.size, observed.size);
        let restored = place_pill(
            bounds,
            1.5,
            (224.0, 36.0),
            Some(dropped.expanded_position),
            true,
            false,
        );
        assert_eq!(restored.position, dropped.position);
        assert_eq!(restored.size, dropped.size);
    }

    #[test]
    fn pill_drop_clamps_to_the_screen_even_if_only_an_edge_is_visible() {
        let screen = ScreenRect {
            origin: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(1920, 1080),
        };
        let bounds = PillBounds {
            screen,
            work_area: screen,
        };
        let observed = ScreenRect {
            origin: PhysicalPosition::new(-180, 500),
            size: PhysicalSize::new(224, 36),
        };
        let (placed, _) =
            place_pill_after_drag(bounds, 1.0, (224.0, 36.0), observed, false, None, false);
        assert_eq!(placed.position, PhysicalPosition::new(0, 500));
    }

    #[test]
    fn default_and_missing_monitor_positions_use_scaled_work_area_position() {
        let screen = ScreenRect {
            origin: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(1920, 1080),
        };
        let bounds = PillBounds {
            screen,
            work_area: ScreenRect {
                size: PhysicalSize::new(1920, 1040),
                ..screen
            },
        };
        for desired in [
            None,
            Some(PhysicalPosition::new(-5000, 900)),
            Some(PhysicalPosition::new(1920, 900)),
        ] {
            let placement = place_pill(bounds, 1.5, (196.0, 32.0), desired, true, false);
            assert_eq!(placement.position, PhysicalPosition::new(1602, 968));
            assert_eq!(placement.size, PhysicalSize::new(294, 48));
        }
    }
}
