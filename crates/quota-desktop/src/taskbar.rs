use tauri::WebviewWindow;
use windows_sys::Win32::Foundation::HWND;

#[path = "../../windows_taskbar.rs"]
mod native;
pub use native::{stop_watching_foreground, watch_foreground};

pub fn sync_pill_order(pill: &WebviewWindow) -> tauri::Result<()> {
    let handle = pill.hwnd()?.0 as usize;
    pill.run_on_main_thread(move || native::sync_pill_order(handle as HWND))
}
