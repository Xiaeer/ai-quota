use anyhow::Result;
use quota_core::AlertEvent;
use tauri::AppHandle;

#[cfg(target_os = "windows")]
pub fn send_toast(app: &AppHandle, alert: &AlertEvent) -> Result<()> {
    use tauri_winrt_notification::Toast;

    let local_build = tauri::is_dev()
        || std::env::current_exe()
            .ok()
            .and_then(|path| path.parent()?.file_name().map(|name| name.to_owned()))
            .is_some_and(|name| name == "debug" || name == "release");
    let identity = if local_build {
        Toast::POWERSHELL_APP_ID
    } else {
        &app.config().identifier
    };
    let activation = app.clone();
    Toast::new(identity)
        .title(&alert.title)
        .text1(&alert.body)
        .on_activated(move |_| {
            crate::windows::run(&activation, |app| {
                crate::windows::show_popover(app, crate::windows::PopoverAnchor::Pill, false, false)
            });
            Ok(())
        })
        .show()
        .map_err(|err| anyhow::anyhow!("系统通知投递失败: {err}"))
}

#[cfg(not(target_os = "windows"))]
pub fn send_toast(app: &AppHandle, alert: &AlertEvent) -> Result<()> {
    use tauri_plugin_notification::NotificationExt;

    app.notification()
        .builder()
        .title(&alert.title)
        .body(&alert.body)
        .show()?;
    Ok(())
}
