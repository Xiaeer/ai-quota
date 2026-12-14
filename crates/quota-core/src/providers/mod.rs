pub mod antigravity;
pub mod codex;

pub const JSONL_HARD_LINE_BYTES: usize = 16 * 1024 * 1024;

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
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

/// Only the background search for metadata-preserving rewrites is paced.
/// Appends, pending audits and explicit verification run independently.
#[derive(Default)]
struct FileRecheck {
    last_check_ms: Option<i64>,
    cursor: usize,
}

impl FileRecheck {
    fn select<'a>(
        &mut self,
        now_ms: i64,
        paths: impl Iterator<Item = &'a PathBuf>,
    ) -> Option<PathBuf> {
        // A one-shot CLI query should not hash the first file on every run.
        let last = self.last_check_ms.get_or_insert(now_ms);
        if now_ms < *last {
            *last = now_ms;
        }
        let elapsed = now_ms.saturating_sub(*last);
        if elapsed < 60_000 {
            return None;
        }

        let paths: Vec<_> = paths.collect();
        let selected = paths.get(self.cursor.checked_rem(paths.len())?)?;
        // Spend about one minute per 8 MiB. Cap the delay so even a
        // continuously growing file cannot stall rotation indefinitely.
        let bytes = selected.metadata().map(|meta| meta.len()).unwrap_or(0);
        let minutes = bytes.div_ceil(8 * 1024 * 1024).clamp(1, 5) as i64;
        if elapsed < minutes * 60_000 {
            return None;
        }
        self.cursor = self.cursor.wrapping_add(1);
        *last = now_ms;
        Some((*selected).clone())
    }
}

#[derive(Clone, Default)]
struct ScanStart<S> {
    offset: u64,
    line: u64,
    state: S,
    anchor: Option<String>,
}

#[derive(Clone, Copy, Default)]
struct ScanPolicy {
    now_ms: i64,
    recheck: bool,
    // Only known single-file sessions in an event-driven pass are eligible.
    hot_append: bool,
}

struct LogFilePlan<S> {
    policy: ScanPolicy,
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
        mut policy: ScanPolicy,
    ) -> Result<Self> {
        let source_path = normalize_prefix_path(&path);
        let key = log_checkpoint_key(scope.provider, scope.key, &source_path);
        let identity = file_identity_for_source(&source_path, meta);
        let len = meta.len();
        let mtime_ms = file_mtime_ms(meta);
        let checkpoint = ledger.file_checkpoint(
            &key,
            len,
            mtime_ms,
            (!policy.recheck).then_some(identity.as_str()),
        )?;
        let has_history = checkpoint.is_some()
            || ledger.has_scan_history(scope.provider, scope.key, &source_path)?;
        // Commit the pending marker with the parser state. A restart or
        // ordinary full discovery must audit it even if the file went quiet.
        // Older clients see a changed identity and rebuild conservatively.
        let pending = checkpoint.as_ref().is_some_and(|cp| {
            cp.file_identity.strip_prefix(PENDING_PREFIX) == Some(identity.as_str())
        });
        let audit = pending && !policy.hot_append;
        let recheck = policy.recheck || audit;
        let start = match checkpoint.filter(|cp| pending || cp.file_identity == identity) {
            Some(cp)
                if cp.byte_offset > len || (cp.byte_offset == len && cp.mtime_ms != mtime_ms) =>
            {
                Some(ScanStart::default())
            }
            Some(cp) if cp.byte_offset == len && !audit => {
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
            Some(cp) => {
                let state = cp
                    .parser_state_json
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<S>(json).ok())
                    .unwrap_or_default();
                let (anchor, partial_len) = checkpoint_info(&state);
                let anchor = anchor.map(str::to_owned);
                if partial_len.is_some_and(|previous| len <= previous) {
                    policy.hot_append = false;
                }
                if !recheck && partial_len == Some(len) && cp.mtime_ms == mtime_ms {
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
            None => Some(ScanStart::default()),
        };
        Ok(Self {
            policy,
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

const PENDING_PREFIX: &str = "pending:";
const CACHE_MIN_BYTES: u64 = 1024 * 1024;
const CACHE_CAPACITY: usize = 32;
const MAX_PREFIX_AGE_MS: i64 = 60_000;

#[derive(Default)]
struct AppendCache {
    entries: VecDeque<CachedPrefix>,
}

struct CachedPrefix {
    identity: String,
    offset: u64,
    hasher: Sha256,
    probes: [u8; 32],
    checked_ms: i64,
}

// Probe the head, interior and previous committed tail. Never include the
// uncommitted partial line. Only the digest is kept alongside the SHA state.
fn prefix_probes(file: &mut File, offset: u64) -> Option<[u8; 32]> {
    let mut buf = [0; 4096];
    let mut hash = Sha256::new();
    let last = offset.checked_sub(buf.len() as u64)?;
    for position in [0, last / 4, last / 2, last - last / 4, last] {
        file.seek(SeekFrom::Start(position)).ok()?;
        file.read_exact(&mut buf).ok()?;
        hash.update(buf.as_slice());
    }
    Some(hash.finalize().into())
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
    AppendCache::default().verify(
        path,
        start_offset,
        expected_old_anchor,
        end_offset,
        parsed_segment_hash,
        ScanPolicy::default(),
    )
}

impl AppendCache {
    fn verify(
        &mut self,
        path: &Path,
        start_offset: u64,
        expected_old_anchor: Option<&str>,
        end_offset: u64,
        parsed_segment_hash: &str,
        policy: ScanPolicy,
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

        // Never trust a cache entry by path alone. A rolled-back transaction
        // or a different writer may have changed the durable cursor.
        let cached = self
            .entries
            .iter()
            .position(|entry| entry.identity == identity)
            .and_then(|index| self.entries.remove(index))
            .filter(|entry| {
                policy.hot_append
                    && !policy.recheck
                    && entry.offset == start_offset
                    && meta.len() > start_offset
                    && (0..MAX_PREFIX_AGE_MS)
                        .contains(&policy.now_ms.saturating_sub(entry.checked_ms))
                    && expected_old_anchor.is_some_and(|anchor| anchor.starts_with("v2:"))
            });
        let pending = cached.is_some();
        let mut checked_ms = policy.now_ms;
        let mut new_hasher = if let Some(entry) = cached {
            if prefix_probes(&mut file, start_offset)? != entry.probes {
                return None;
            }
            // The last probe ends exactly at the start of the new segment.
            checked_ms = entry.checked_ms;
            entry.hasher
        } else {
            Sha256::new()
        };
        // v2 hashes the bytes alone. Finalize a clone at the old boundary, then
        // continue the same SHA state. Legacy anchors include a length prefix.

        let mut buf = [0u8; 64 * 1024];

        // Phase 1: match the checkpoint's digest, using either a fresh read
        // or the probed in-process SHA state for `[0..start_offset]`
        if start_offset > 0 {
            let expected = expected_old_anchor?;
            let mut legacy = (!expected.starts_with("v2:")).then(|| {
                let mut hash = Sha256::new();
                hash.update(start_offset.to_le_bytes());
                hash
            });
            let mut remaining = if pending { 0 } else { start_offset };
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
        let new_hash = digest_to_hex(&new_hasher.clone().finalize());
        let segment = if start_offset == 0 {
            new_hash.as_str()
        } else {
            &digest_to_hex(&seg_hasher.finalize())
        };
        if segment != parsed_segment_hash {
            return None;
        }

        if end_offset >= CACHE_MIN_BYTES && policy.now_ms != 0 {
            if let Some(probes) = prefix_probes(&mut file, end_offset) {
                if self.entries.len() == CACHE_CAPACITY {
                    self.entries.pop_front();
                }
                self.entries.push_back(CachedPrefix {
                    identity: identity.clone(),
                    offset: end_offset,
                    hasher: new_hasher,
                    probes,
                    checked_ms,
                });
            }
        }
        Some(VerifiedFileAnchor {
            anchor_hash: format!("v2:{new_hash}"),
            mtime_ms,
            file_identity: if pending {
                format!("{PENDING_PREFIX}{identity}")
            } else {
                identity
            },
        })
    }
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
