pub mod antigravity;
pub mod codex;

pub const JSONL_HARD_LINE_BYTES: usize = 16 * 1024 * 1024;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Result;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::ledger::{Ledger, ScanBatchChanges, ScanScope};
use crate::model::{ProviderDiagnostics, ProviderId, QuotaSnapshot, ScanCheckpoint, UsageEvent};

#[derive(Debug, Default)]
pub struct ProviderScanOutput {
    pub events: Vec<UsageEvent>,
    pub snapshots: Vec<QuotaSnapshot>,
    pub diagnostics: ProviderDiagnostics,
    pub changed: bool,
}

pub trait QuotaProvider: Send {
    fn id(&self) -> ProviderId;
    fn scope_key(&self) -> String;
    fn watch_paths(&self) -> Vec<PathBuf>;
    fn collect_incremental(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput>;

    /// A watcher may coalesce expensive optional work. Explicit reads remain immediate.
    fn collect_automatic(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        self.collect_incremental(ledger, now_ms)
    }

    fn collect_changed(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
        _paths: &[PathBuf],
    ) -> Result<ProviderScanOutput> {
        self.collect_automatic(ledger, now_ms)
    }

    fn verify_and_collect(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        self.collect_incremental(ledger, now_ms)
    }
}

#[derive(Default)]
struct ScanBatch {
    events: Vec<UsageEvent>,
    snapshots: Vec<QuotaSnapshot>,
    checkpoints: Vec<ScanCheckpoint>,
    replaced_paths: Vec<String>,
}

impl ScanBatch {
    /// A rebuild replaces the history of a whole session. Keep its old rows and cursors
    /// until every copy can be scanned. Verified appends and first reads can commit independently.
    fn append_group(&mut self, group: Self, rebuild: bool, complete: bool) -> bool {
        if rebuild && !complete {
            return false;
        }
        self.events.extend(group.events);
        self.snapshots.extend(group.snapshots);
        self.checkpoints.extend(group.checkpoints);
        self.replaced_paths.extend(group.replaced_paths);
        true
    }

    fn commit(
        &self,
        ledger: &mut Ledger,
        scope: ScanScope<'_>,
        generation: i64,
    ) -> Result<Option<(usize, usize)>> {
        ledger.commit_scanned(
            scope,
            generation,
            ScanBatchChanges {
                replace_paths: &self.replaced_paths,
                events: &self.events,
                snapshots: &self.snapshots,
                checkpoints: &self.checkpoints,
            },
        )
    }
}

fn collect_with_retry(
    mut scan: impl FnMut() -> Result<Option<ProviderScanOutput>>,
) -> Result<ProviderScanOutput> {
    for _ in 0..2 {
        if let Some(output) = scan()? {
            return Ok(output);
        }
    }
    let mut output = ProviderScanOutput::default();
    output
        .diagnostics
        .warnings
        .push("同一账本作用域正在由另一实例更新，本次采集已放弃，稍后重试".into());
    Ok(output)
}

/// Metadata-preserving rewrites are checked on demand and in a rotating idle pass.
/// At most one unchanged file per provider is read each minute by automatic scans.
#[derive(Default)]
struct FileRecheck {
    next_at_ms: Option<i64>,
    cursor: usize,
}

impl FileRecheck {
    fn select(&mut self, now_ms: i64, paths: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
        // Reserve the rotating pass for long-lived watchers. A one-shot CLI
        // query would otherwise hash the same first file on every invocation.
        let deadline = self
            .next_at_ms
            .get_or_insert_with(|| now_ms.saturating_add(60_000));
        if now_ms < *deadline {
            return None;
        }
        let paths: Vec<_> = paths.collect();
        let selected = paths.get(self.cursor.checked_rem(paths.len())?)?.clone();
        self.cursor = self.cursor.wrapping_add(1);
        *deadline = now_ms.saturating_add(60_000);
        Some(selected)
    }
}

#[derive(Clone, Default)]
struct ScanStart<S> {
    offset: u64,
    line: u64,
    state: S,
    anchor: Option<String>,
}

struct LogFilePlan<S> {
    path: PathBuf,
    source_path: String,
    key: String,
    has_history: bool,
    start: Option<ScanStart<S>>,
}

impl<S: Clone + Default + DeserializeOwned> LogFilePlan<S> {
    fn new(
        ledger: &Ledger,
        scope: ScanScope<'_>,
        path: PathBuf,
        meta: &std::fs::Metadata,
        checkpoint_info: fn(&S) -> (Option<&str>, Option<u64>),
        recheck: bool,
    ) -> Result<Self> {
        let source_path = normalize_prefix_path(&path);
        let key = log_checkpoint_key(scope.provider, scope.key, &source_path);
        let checkpoint = ledger.file_checkpoint(&key, meta.len(), file_mtime_ms(meta), recheck)?;
        let has_history = checkpoint.is_some()
            || ledger.has_scan_history(scope.provider, scope.key, &source_path)?;
        let identity = file_identity_for_source(&source_path, meta);
        let len = meta.len();
        let start = match checkpoint.filter(|cp| cp.file_identity == identity) {
            Some(cp) if cp.byte_offset == len && cp.mtime_ms == file_mtime_ms(meta) => {
                if recheck && len > 0 {
                    let saved = cp
                        .parser_state_json
                        .as_deref()
                        .and_then(|json| serde_json::from_str::<S>(json).ok())
                        .and_then(|state| checkpoint_info(&state).0.map(str::to_owned));
                    if saved.as_ref().is_none_or(|hash| {
                        hash_file_prefix(&path, len, !hash.starts_with("v2:")).as_ref()
                            != Some(hash)
                    }) {
                        Some(ScanStart::default())
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Some(cp) if cp.byte_offset < len => {
                let state = cp
                    .parser_state_json
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<S>(json).ok())
                    .unwrap_or_default();
                let (anchor, partial_len) = checkpoint_info(&state);
                let anchor = anchor.map(str::to_owned);
                // The post-scan pass validates this prefix and the staged suffix together.
                if !recheck && partial_len == Some(len) && cp.mtime_ms == file_mtime_ms(meta) {
                    None
                } else if cp.byte_offset > 0 && anchor.is_none() {
                    Some(ScanStart::default())
                } else {
                    Some(ScanStart {
                        offset: cp.byte_offset,
                        line: cp.line_number,
                        state,
                        anchor,
                    })
                }
            }
            _ => Some(ScanStart::default()),
        };
        Ok(Self {
            path,
            source_path,
            key,
            has_history,
            start,
        })
    }

    fn requires_rebuild(&self) -> bool {
        self.has_history && self.start.as_ref().is_some_and(|start| start.offset == 0)
    }

    fn start(&self, rebuild: bool) -> Option<ScanStart<S>> {
        if rebuild {
            Some(ScanStart::default())
        } else {
            self.start.clone()
        }
    }
}

pub(crate) fn log_checkpoint_key(provider: ProviderId, scope: &str, source_path: &str) -> String {
    let prefix = match provider {
        ProviderId::Codex => "cdx",
        ProviderId::Antigravity => "agy",
    };
    format!("{prefix}:{scope}:{source_path}")
}

pub fn digest_to_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    digest_to_hex(&hasher.finalize())
}

pub fn normalize_scope_path(path: &Path) -> String {
    let abs = fs_canonical_or_abs(path);
    let s = abs.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// Normalizes any path (existing OR already deleted) to forward-slash form with Windows
/// verbatim `\\?\` prefixes removed so directory prefix matching works reliably across OSes.
pub fn normalize_prefix_path(path: &Path) -> String {
    let abs = fs_canonical_or_abs(path);
    let raw = abs.to_string_lossy().replace('\\', "/");
    let stripped = raw
        .strip_prefix("//?/UNC/")
        .map(|rest| format!("//{rest}"))
        .or_else(|| raw.strip_prefix("//?/").map(str::to_string))
        .unwrap_or(raw);
    let trimmed = stripped.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// Computes an exact streaming SHA-256 over every byte in `[0..byte_offset]` of `path` using a
/// fixed 64 KiB buffer, so ANY in-place modification anywhere before `byte_offset` (even inside
/// large files > 64 KiB that also grew via append) is guaranteed to trigger a full rescan from 0.
pub fn file_anchor_hash(path: &Path, byte_offset: u64) -> Option<String> {
    hash_file_prefix(path, byte_offset, false)
}

fn hash_file_prefix(path: &Path, byte_offset: u64, legacy: bool) -> Option<String> {
    if byte_offset == 0 {
        return Some(String::new());
    }
    let file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < byte_offset {
        return None;
    }

    let mut hasher = Sha256::new();
    if legacy {
        hasher.update(byte_offset.to_le_bytes());
    }

    let mut reader = file.take(byte_offset);
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    if total != byte_offset {
        return None;
    }

    let hash = digest_to_hex(&hasher.finalize());
    Some(if legacy { hash } else { format!("v2:{hash}") })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFileAnchor {
    pub anchor_hash: String,
    pub mtime_ms: i64,
    pub file_identity: String,
}

/// Atomically (in a single sequential pass over one open file handle) verifies after an
/// incremental or full scan that:
/// 1. If `start_offset > 0`, bytes `[0..start_offset]` STILL hash to `expected_old_anchor`.
/// 2. Bytes `[start_offset..end_offset]` STILL hash to `parsed_segment_hash`.
///
/// Returns the new anchor hash for `[0..end_offset]` (plus up-to-date metadata) ONLY when BOTH
/// checks pass, closing the TOCTOU race where a concurrent in-place rewrite during scanning could
/// otherwise be laundered into a fresh checkpoint anchor hash.
pub fn verify_file_anchor_after_scan(
    path: &Path,
    start_offset: u64,
    expected_old_anchor: Option<&str>,
    end_offset: u64,
    parsed_segment_hash: &str,
) -> Option<VerifiedFileAnchor> {
    if end_offset < start_offset {
        return None;
    }
    if start_offset > 0 && expected_old_anchor.is_none() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if meta.len() < end_offset {
        return None;
    }
    let mtime_ms = file_mtime_ms(&meta);
    let identity = file_identity(path, &meta);

    if end_offset == 0 {
        let empty_seg = digest_to_hex(&Sha256::new().finalize());
        if parsed_segment_hash != empty_seg {
            return None;
        }
        return Some(VerifiedFileAnchor {
            anchor_hash: String::new(),
            mtime_ms,
            file_identity: identity,
        });
    }

    let mut new_hasher = Sha256::new();
    // v2 hashes the bytes alone. Finalize a clone at the old boundary, then
    // continue the same SHA state. Legacy anchors include a length prefix.

    let mut buf = [0u8; 64 * 1024];

    // Phase 1: verify unchanged prefix `[0..start_offset]`
    if start_offset > 0 {
        let expected = expected_old_anchor?;
        let mut legacy = (!expected.starts_with("v2:")).then(|| {
            let mut hash = Sha256::new();
            hash.update(start_offset.to_le_bytes());
            hash
        });
        let mut remaining = start_offset;
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = file.read(&mut buf[..to_read]).ok()?;
            if n == 0 {
                return None;
            }
            if let Some(hash) = &mut legacy {
                hash.update(&buf[..n]);
            }
            new_hasher.update(&buf[..n]);
            remaining -= n as u64;
        }
        let old = legacy.unwrap_or_else(|| new_hasher.clone());
        if digest_to_hex(&old.finalize()) != expected.strip_prefix("v2:").unwrap_or(expected) {
            return None;
        }
    }

    // Phase 2: verify exact scanned segment `[start_offset..end_offset]`
    let mut seg_hasher = Sha256::new();
    let mut remaining = end_offset - start_offset;
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..to_read]).ok()?;
        if n == 0 {
            return None;
        }
        if start_offset != 0 {
            seg_hasher.update(&buf[..n]);
        }
        new_hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    let new_hash = digest_to_hex(&new_hasher.finalize());
    let segment = if start_offset == 0 {
        new_hash.as_str()
    } else {
        &digest_to_hex(&seg_hasher.finalize())
    };
    if segment != parsed_segment_hash {
        return None;
    }

    Some(VerifiedFileAnchor {
        anchor_hash: format!("v2:{new_hash}"),
        mtime_ms,
        file_identity: identity,
    })
}

fn lexical_clean(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn fs_canonical_or_abs(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let raw_abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let abs = lexical_clean(&raw_abs);
    // Canonicalize the deepest existing ancestor so symlinks and Windows 8.3 short paths
    // resolve identically even for already-deleted files!
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.as_path();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cur = parent;
    }
    abs
}

pub fn file_mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn file_identity(path: &Path, meta: &std::fs::Metadata) -> String {
    file_identity_for_source(&normalize_prefix_path(path), meta)
}

fn file_identity_for_source(source_path: &str, meta: &std::fs::Metadata) -> String {
    let created = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    format!("{source_path}:{created}")
}
