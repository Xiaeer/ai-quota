use std::fs::{self, File, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::providers::sha256_hex;

const COPY_PREFIX: &str = "copy-";
const LEASE_FILE: &str = "lease";

pub(super) struct CopyDirectory {
    path: PathBuf,
    lease: Option<File>,
}

impl CopyDirectory {
    pub fn create_budgeted(bytes: u64) -> Result<Self> {
        Self::create_with_limit(&spool_root(), bytes)
    }

    #[cfg(test)]
    fn create_in(root: &Path) -> Result<Self> {
        Self::create_with_limit(root, 0)
    }

    fn create_with_limit(root: &Path, bytes: u64) -> Result<Self> {
        match create_private_root(root) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("创建 Codex 副本目录失败"),
        }
        // Hold the spool lock until the new directory has a locked lease.
        let _spool_lock = lock_spool(root)?;
        if let Err(error) = sweep(root) {
            eprintln!("Codex 临时副本回收失败: {error:#}");
        }
        if bytes > 0 {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            reserve_copy_bytes(root, bytes, now)?;
        }
        let directory = tempfile::Builder::new()
            .prefix(COPY_PREFIX)
            .tempdir_in(root)?;
        let lease = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(directory.path().join(LEASE_FILE))?;
        lease.lock()?;
        Ok(Self {
            path: directory.keep(),
            lease: Some(lease),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CopyDirectory {
    fn drop(&mut self) {
        let Some(root) = self.path.parent() else {
            return;
        };
        let Ok(_spool_lock) = lock_spool(root) else {
            // A later sweep can reclaim this copy once the lease drops.
            return;
        };
        // Releasing the lease and removing the directory must be atomic to a sweep.
        drop(self.lease.take());
        let _ = fs::remove_dir_all(&self.path);
    }
}

// Account before opening a destination. Failed copies still consume their
// reservation. CLI and GUI share the same counter under the existing spool lock.
const HOURLY_COPY_BYTES: u64 = 256 * 1024 * 1024;

fn reserve_copy_bytes(root: &Path, bytes: u64, now: u64) -> Result<()> {
    let path = root.join("copy_budget.json");
    let (start, used) = if check_regular_file_if_present(&path)? {
        let previous: (u64, u64) = serde_json::from_reader(File::open(&path)?)?;
        if now.saturating_sub(previous.0) >= 3600 {
            (now, 0)
        } else {
            previous
        }
    } else {
        (now, 0)
    };
    anyhow::ensure!(
        bytes <= HOURLY_COPY_BYTES.saturating_sub(used),
        "日志恢复副本超过每小时 256 MiB 限额，本次跳过（已预留 {used} 字节，需 {bytes} 字节）"
    );
    crate::config::write_string_atomic(&path, &serde_json::to_string(&(start, used + bytes))?)
}

fn create_private_root(root: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(root)
    }
    #[cfg(not(unix))]
    fs::create_dir(root)
}

fn spool_root() -> PathBuf {
    let user_dir = dirs::home_dir().unwrap_or_default();
    let user_hash = sha256_hex(&user_dir.to_string_lossy());
    std::env::temp_dir().join(format!("ai-quota-logs2-v1-{}", &user_hash[..16]))
}

pub(crate) fn cleanup_abandoned_logs_copies() -> Result<()> {
    cleanup(&spool_root())
}

fn cleanup(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => {
            result?;
            let _spool_lock = lock_spool(root)?;
            sweep(root)
        }
    }
}

fn lock_spool(root: &Path) -> Result<File> {
    let meta = fs::symlink_metadata(root)?;
    anyhow::ensure!(
        meta.is_dir() && !is_link(&meta),
        "Codex 副本目录不是普通目录"
    );
    let lock_path = root.join("spool.lock");
    check_regular_file_if_present(&lock_path)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.lock()?;
    Ok(lock)
}

fn sweep(root: &Path) -> Result<()> {
    let mut cleanup_error = None;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path());
        let Ok(meta) = meta else {
            continue;
        };
        if !entry.file_name().to_string_lossy().starts_with(COPY_PREFIX)
            || !meta.is_dir()
            || is_link(&meta)
        {
            continue;
        }
        let lease_path = entry.path().join(LEASE_FILE);
        let Ok(has_lease) = check_regular_file_if_present(&lease_path) else {
            continue;
        };
        if has_lease {
            let Ok(lease) = File::options().read(true).write(true).open(&lease_path) else {
                continue;
            };
            if lease.try_lock().is_err() {
                continue;
            }
        }
        match fs::remove_dir_all(entry.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            // An indexer or backup tool may still have a file open. Retry this copy
            // on the next sweep and continue collecting the other abandoned copies.
            Err(error) => {
                cleanup_error.get_or_insert_with(|| {
                    anyhow::Error::from(error).context(format!(
                        "清理 Codex 临时副本 {} 失败",
                        entry.path().display()
                    ))
                });
            }
        }
    }
    cleanup_error.map_or(Ok(()), Err)
}

fn check_regular_file_if_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
        Ok(meta) => {
            anyhow::ensure!(
                meta.is_file() && !is_link(&meta),
                "Codex 副本锁不是普通文件"
            );
            Ok(true)
        }
    }
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD_ROOT: &str = "AI_QUOTA_TEST_LOG_COPY_SPOOL";

    #[test]
    fn copy_budget_survives_reopening_and_rejects_excess_before_copying() {
        let root = tempfile::tempdir().unwrap();
        reserve_copy_bytes(root.path(), HOURLY_COPY_BYTES - 1, 100).unwrap();
        reserve_copy_bytes(root.path(), 1, 101).unwrap();
        assert!(reserve_copy_bytes(root.path(), 1, 3699).is_err());
        reserve_copy_bytes(root.path(), HOURLY_COPY_BYTES, 3700).unwrap();
        assert!(reserve_copy_bytes(root.path(), 1, 3700).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn busy_abandoned_copy_does_not_block_new_copies_or_other_cleanup() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let abandoned = root.join("copy-busy");
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join(LEASE_FILE), b"").unwrap();
        let held = File::options()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(abandoned.join("logs_2.sqlite"))
            .unwrap();
        let other = root.join("copy-removable");
        fs::create_dir(&other).unwrap();

        let copy = CopyDirectory::create_in(root).unwrap();
        assert!(copy.path().is_dir());
        assert!(abandoned.is_dir());
        assert!(!other.exists());
        drop(held);
        cleanup(root).unwrap();
        assert!(!abandoned.exists());
        assert!(copy.path().is_dir());
    }

    #[test]
    fn concurrent_scans_can_create_and_release_copies() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("spool");
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..200 {
                        let copy = CopyDirectory::create_in(&root).unwrap();
                        fs::write(copy.path().join("logs_2.sqlite"), b"fixture").unwrap();
                    }
                });
            }
        });
        let entries: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["spool.lock"]);
    }

    #[test]
    fn abandoned_copy_child() {
        let Some(root) = std::env::var_os(CHILD_ROOT) else {
            return;
        };
        let copy = CopyDirectory::create_in(Path::new(&root)).unwrap();
        fs::write(
            copy.path().join("logs_2.sqlite"),
            b"synthetic sqlite fixture",
        )
        .unwrap();
        std::process::exit(0);
    }

    #[test]
    fn next_start_removes_abandoned_copies_and_preserves_live_leases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("spool");
        let active_copy = CopyDirectory::create_in(&root).unwrap();
        fs::write(root.join("unrelated.txt"), b"preserve").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "providers::codex::log_copy_spool::tests::abandoned_copy_child",
            ])
            .env(CHILD_ROOT, &root)
            .status()
            .unwrap();
        assert!(status.success());
        let copies = || {
            fs::read_dir(&root)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(COPY_PREFIX))
                .count()
        };
        assert_eq!(copies(), 2);
        cleanup(&root).unwrap();
        assert_eq!(copies(), 1);
        assert!(active_copy.path().is_dir());
        assert!(root.join("unrelated.txt").is_file());
        drop(active_copy);
        assert_eq!(copies(), 0);
    }
}
