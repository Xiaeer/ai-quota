use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const UI_INPUTS: &[&str] = &[
    "index.html",
    "package.json",
    "package-lock.json",
    "tsconfig.json",
    "vite.config.ts",
    "scripts/build-frontend.mjs",
    "src",
    "public",
];
const STAMP: &str = ".build-stamp";

fn main() {
    let ui = Path::new("../../ui");
    for path in UI_INPUTS
        .iter()
        .map(|entry| ui.join(entry))
        .filter(|path| path.exists())
    {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!("cargo:rerun-if-changed={}", ui.join("dist").display());
    ensure_frontend(ui).expect("无法准备与源码匹配的前端产物");

    // The installer hook builds the sidecar after the host is compiled. Keep
    // Tauri's Cargo build helper from trying to copy it over the CLI target.
    let overlay = std::env::var("TAURI_CONFIG").unwrap_or_else(|_| "{}".to_owned());
    let mut overlay: serde_json::Value =
        serde_json::from_str(&overlay).expect("无效的 TAURI_CONFIG");
    overlay["bundle"]["externalBin"] = serde_json::Value::Null;
    std::env::set_var("TAURI_CONFIG", overlay.to_string());

    let manifest = tauri_build::AppManifest::new().commands(&[
        "get_dashboard_snapshot",
        "get_session_requests",
        "get_pill_snapshot",
        "force_refresh",
        "get_config",
        "get_desktop_preferences",
        "save_config",
        "get_effective_pricing",
        "save_pricing_override",
        "delete_pricing_override",
        "preview_official_pricing_update",
        "apply_pricing_update",
        "setup_agy_statusline",
        "toggle_popover",
        "focus_popover",
        "hide_popover",
        "resize_popover",
        "open_dashboard",
        "toggle_pill",
        "set_pill_hovered",
        "update_pill_drag",
        "set_popover_hovered",
        "show_pill_menu",
        "get_web_server_status",
        "toggle_web_server",
        "open_external_url",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("构建桌面宿主权限清单失败");
}

fn ensure_frontend(ui: &Path) -> io::Result<()> {
    if frontend_is_current(ui)? {
        return Ok(());
    }
    println!("cargo:warning=正在构建已变更的本地 UI");
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let output = Command::new(npm)
        .current_dir(ui)
        .args(["run", "build"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "npm run build 失败。确认 ui 的依赖已安装。\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )));
    }
    if !frontend_is_current(ui)? {
        return Err(io::Error::other("前端源码或产物与构建指纹不一致"));
    }
    Ok(())
}

fn frontend_is_current(ui: &Path) -> io::Result<bool> {
    let dist = ui.join("dist");
    let Ok(stamp) = fs::read_to_string(dist.join(STAMP)) else {
        return Ok(false);
    };
    let expected = format!(
        "{}\n{}\n",
        fingerprint(ui, UI_INPUTS)?,
        fingerprint(&dist, &[""])?
    );
    Ok(dist.join("index.html").is_file() && stamp == expected)
}

fn fingerprint(root: &Path, entries: &[&str]) -> io::Result<String> {
    let mut paths = Vec::new();
    for entry in entries {
        let path = root.join(entry);
        if path.exists() {
            collect_files(&path, &mut paths)?;
        }
    }
    let mut files: Vec<_> = paths
        .iter()
        .map(|path| {
            let name = path.strip_prefix(root).expect("前端文件必须位于指纹目录中");
            (name.to_string_lossy().replace('\\', "/"), path)
        })
        .filter(|(name, _)| name != STAMP)
        .collect();
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (name, path) in files {
        hasher.update(name);
        hasher.update(b"\0");
        hasher.update(fs::read(path)?);
        hasher.update(b"\0");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files(path: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            collect_files(&entry?.path(), files)?;
        }
    } else {
        files.push(path.to_path_buf());
    }
    Ok(())
}
