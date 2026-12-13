use std::{cell::Cell, io, ptr::null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindow, GetWindowLongW, GetWindowRect, IsWindowVisible, KillTimer, SetTimer,
    SetWindowPos, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GW_HWNDPREV, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, WINEVENT_OUTOFCONTEXT, WS_EX_TOPMOST,
};

const FOREGROUND_TIMER: usize = 0xA170;
const TASKBAR_SETTLE_MS: u32 = 50;

thread_local! {
    // Out-of-context notifications arrive on the window thread that installs this hook.
    static FOREGROUND_HOOK: Cell<Option<(HWND, HWINEVENTHOOK)>> = const { Cell::new(None) };
}

pub fn watch_foreground(pill: HWND) -> io::Result<()> {
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_null() {
        return Err(io::Error::last_os_error());
    }
    FOREGROUND_HOOK.set(Some((pill, hook)));
    Ok(())
}

pub fn stop_watching_foreground(pill: HWND) {
    if let Some((window, hook)) = FOREGROUND_HOOK.get() {
        if window != pill {
            return;
        }
        FOREGROUND_HOOK.set(None);
        unsafe {
            KillTimer(pill, FOREGROUND_TIMER);
            UnhookWinEvent(hook);
        }
    }
}

unsafe extern "system" fn foreground_changed(
    hook: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if let Some((pill, current)) = FOREGROUND_HOOK.get() {
        if hook != current {
            return;
        }
        schedule_restore(pill);
    }
}

// Explorer can reorder the taskbar after a foreground change or the end of a drag.
// Coalesce these notifications on the pill's window thread.
fn schedule_restore(pill: HWND) {
    unsafe { SetTimer(pill, FOREGROUND_TIMER, TASKBAR_SETTLE_MS, Some(on_timer)) };
}

unsafe extern "system" fn on_timer(pill: HWND, _: u32, timer: usize, _: u32) {
    // An already queued timer message can outlive the hook or window.
    if FOREGROUND_HOOK
        .get()
        .is_some_and(|(window, _)| window == pill)
    {
        unsafe { KillTimer(pill, timer) };
        restore_order(pill);
    }
}

pub fn sync_pill_order(pill: HWND) {
    restore_order(pill);
    if FOREGROUND_HOOK
        .get()
        .is_some_and(|(window, _)| window == pill)
    {
        schedule_restore(pill);
    }
}

pub fn restore_order(pill: HWND) {
    let Some(pill_bounds) = visible_bounds(pill) else {
        return;
    };

    for class in [
        windows_sys::w!("Shell_TrayWnd"),
        windows_sys::w!("Shell_SecondaryTrayWnd"),
    ] {
        let find_after = |window| unsafe { FindWindowExW(null_mut(), window, class, null_mut()) };
        // FindWindowEx walks the Z order. The first match below the pill bounds the search.
        let below_pill = find_after(pill);
        let mut taskbar = find_after(null_mut());
        while taskbar != below_pill && !taskbar.is_null() {
            if visible_bounds(taskbar).is_some_and(|bar| intersects(pill_bounds, bar)) {
                raise_above_taskbar(pill, taskbar);
                return;
            }
            taskbar = find_after(taskbar);
        }
    }
}

fn visible_bounds(window: HWND) -> Option<RECT> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        (IsWindowVisible(window) != 0 && GetWindowRect(window, &mut rect) != 0).then_some(rect)
    }
}

fn intersects(a: RECT, b: RECT) -> bool {
    a.left.max(b.left) < a.right.min(b.right) && a.top.max(b.top) < a.bottom.min(b.bottom)
}

fn raise_above_taskbar(pill: HWND, taskbar: HWND) {
    let above = unsafe { GetWindow(taskbar, GW_HWNDPREV) };
    // Insert just above the taskbar when possible, preserving the order of menus and other
    // topmost windows. Fall back to the topmost group if the taskbar is at its top.
    let insert_after = if !above.is_null()
        && unsafe { GetWindowLongW(above, GWL_EXSTYLE) as u32 } & WS_EX_TOPMOST != 0
    {
        above
    } else {
        HWND_TOPMOST
    };
    if unsafe {
        SetWindowPos(
            pill,
            insert_after,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
        )
    } == 0
    {
        eprintln!("无法恢复悬浮胶囊层级: {}", io::Error::last_os_error());
    }
}
