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

pub fn prepare() {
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
}

fn ensure_frontend(ui: &Path) -> io::Result<()> {
    // Cargo may run the two desktop build scripts at the same time. Only one
    // should regenerate dist, and the other must wait for its completed stamp.
    let target = Path::new("../../target");
    fs::create_dir_all(target)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(target.join(".quota-frontend.lock"))?;
    lock.lock()?;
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
