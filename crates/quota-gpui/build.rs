#[path = "../frontend_build.rs"]
mod frontend_build;

fn main() {
    if cfg!(feature = "panels") {
        frontend_build::prepare();
    }

    #[cfg(windows)]
    {
        const ICON: &str = "../quota-desktop/icons/icon.ico";
        println!("cargo:rerun-if-changed={ICON}");
        tauri_winres::WindowsResource::new()
            .set_icon(ICON)
            .set("ProductName", "AI Quota")
            .set("FileDescription", "AI Quota")
            .set("OriginalFilename", "ai-quota-gpui.exe")
            .compile()
            .expect("无法嵌入 Windows 应用图标和版本信息");
    }
}
