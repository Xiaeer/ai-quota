use anyhow::Result;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use crate::model::{ProviderId, QuotaSnapshot, ScanCheckpoint, UsageEvent};

use super::{upsert_quota_snapshots_in_tx, upsert_usage_events_in_tx, Ledger};

pub(crate) fn usage_cutoff_ms(now_ms: i64, retention_days: u32) -> i64 {
    now_ms.saturating_sub(i64::from(retention_days.max(15)) * 86_400_000)
}

#[derive(Clone, Copy)]
pub(crate) struct ScanScope<'a> {
    pub provider: ProviderId,
    pub key: &'a str,
}

pub(crate) struct ScanBatchChanges<'a> {
    pub replace_paths: &'a [String],
    pub events: &'a [UsageEvent],
    pub snapshots: &'a [QuotaSnapshot],
    pub checkpoints: &'a [ScanCheckpoint],
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ScanVersion {
    pub generation: i64,
    pub data_generation: i64,
}

fn read_scan_version(conn: &rusqlite::Connection, scope: ScanScope<'_>) -> Result<ScanVersion> {
    Ok(conn
        .query_row(
            "SELECT generation, data_generation FROM scan_scope_versions
         WHERE provider = ?1 AND scope_key = ?2",
            params![scope.provider.as_str(), scope.key],
            |row| {
                Ok(ScanVersion {
                    generation: row.get(0)?,
                    data_generation: row.get(1)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

pub(super) fn advance_scan_version(
    tx: &Transaction<'_>,
    scope: ScanScope<'_>,
    data_changed: bool,
) -> Result<()> {
    tx.execute(
        "INSERT INTO scan_scope_versions (provider, scope_key, generation, data_generation)
         VALUES (?1, ?2, 1, ?3)
         ON CONFLICT(provider, scope_key) DO UPDATE SET
           generation = generation + 1,
           data_generation = data_generation + excluded.data_generation",
        params![scope.provider.as_str(), scope.key, data_changed],
    )?;
    Ok(())
}

impl Ledger {
    pub(crate) fn scan_version(&self, scope: ScanScope<'_>) -> Result<ScanVersion> {
        read_scan_version(&self.conn, scope)
    }

    /// A staged scan may only replace rows and cursors from its planning generation.
    /// Taking SQLite's write lock before comparing serializes this check with other processes.
    pub(crate) fn commit_scanned(
        &mut self,
        scope: ScanScope<'_>,
        expected_generation: i64,
        changes: ScanBatchChanges<'_>,
    ) -> Result<Option<(usize, usize)>> {
        if changes.replace_paths.is_empty()
            && changes.events.is_empty()
            && changes.snapshots.is_empty()
            && changes.checkpoints.is_empty()
        {
            return Ok(Some((0, 0)));
        }
        // A large import touches many index pages repeatedly. A small cache
        // spills dirty pages to the WAL over and over before the same commit.
        // Keep the default memory footprint for routine incremental scans.
        if changes.events.len() + changes.snapshots.len() < 32_768 {
            return self.write_scan(scope, expected_generation, changes);
        }
        let previous: i64 = self
            .conn
            .pragma_query_value(None, "cache_size", |r| r.get(0))?;
        if previous <= -16_384 {
            return self.write_scan(scope, expected_generation, changes);
        }
        self.conn.pragma_update(None, "cache_size", -16_384)?;
        let result = self.write_scan(scope, expected_generation, changes);
        // Restore on rollback too. Cache housekeeping cannot invalidate a commit.
        let _ = self.conn.pragma_update(None, "cache_size", previous);
        let _ = self.conn.execute_batch("PRAGMA shrink_memory");
        result
    }

    fn write_scan(
        &mut self,
        scope: ScanScope<'_>,
        expected_generation: i64,
        changes: ScanBatchChanges<'_>,
    ) -> Result<Option<(usize, usize)>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if read_scan_version(&tx, scope)?.generation != expected_generation {
            return Ok(None);
        }
        let mut ev_changed = 0;
        let mut snap_changed = 0;
        if !changes.replace_paths.is_empty() {
            let mut del_ev = tx.prepare(
                "DELETE FROM usage_events WHERE provider = ?1 AND scope_key = ?2 AND source_path = ?3",
            )?;
            let mut del_snap = tx.prepare(
                "DELETE FROM quota_snapshots WHERE provider = ?1 AND scope_key = ?2 AND source_path = ?3",
            )?;
            for path in changes.replace_paths {
                let args = params![scope.provider.as_str(), scope.key, path];
                ev_changed += del_ev.execute(args)?;
                snap_changed += del_snap.execute(args)?;
            }
        }
        ev_changed += upsert_usage_events_in_tx(&tx, scope.key, changes.events)?;
        snap_changed += upsert_quota_snapshots_in_tx(&tx, scope.key, changes.snapshots)?;
        upsert_checkpoints_in_tx(&tx, scope.key, changes.checkpoints)?;
        advance_scan_version(&tx, scope, ev_changed > 0 || snap_changed > 0)?;
        tx.commit()?;
        Ok(Some((ev_changed, snap_changed)))
    }

    pub(crate) fn has_scan_history(
        &self,
        provider: ProviderId,
        scope: &str,
        source_path: &str,
    ) -> Result<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT EXISTS (
                SELECT 1 FROM usage_events
                WHERE provider = ?1 AND scope_key = ?2 AND source_path = ?3
                UNION ALL
                SELECT 1 FROM quota_snapshots
                WHERE provider = ?1 AND scope_key = ?2 AND source_path = ?3
            )",
        )?;
        Ok(stmt.query_row(params![provider.as_str(), scope, source_path], |r| r.get(0))?)
    }

    /// Compatibility entry point for callers intentionally applying one policy to the entire ledger.
    pub fn prune(
        &mut self,
        now_ms: i64,
        usage_retention_days: u32,
        snapshot_retention_days: u32,
    ) -> Result<()> {
        let scope_keys = {
            let mut stmt = self.conn.prepare(
                "SELECT provider, scope_key FROM usage_events
                 UNION SELECT provider, scope_key FROM quota_snapshots",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        self.prune_scopes(
            scope_keys.iter().filter_map(|(provider, key)| {
                ProviderId::from_db(provider).map(|provider| ScanScope { provider, key })
            }),
            now_ms,
            usage_retention_days,
            snapshot_retention_days,
        )
    }

    pub(crate) fn has_expired(
        &self,
        scope: ScanScope<'_>,
        now_ms: i64,
        usage_days: u32,
        snapshot_days: u32,
    ) -> Result<bool> {
        let usage = usage_cutoff_ms(now_ms, usage_days);
        let snapshots = now_ms.saturating_sub(i64::from(snapshot_days.max(8)) * 86_400_000);
        Ok(self.conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM usage_events WHERE provider=?1 AND scope_key=?2 AND timestamp_ms < ?3)
                 OR EXISTS(SELECT 1 FROM quota_snapshots WHERE provider=?1 AND scope_key=?2 AND observed_at_ms < ?4)"
        )?.query_row(params![scope.provider.as_str(),scope.key,usage,snapshots], |row| row.get(0))?)
    }

    pub(crate) fn prune_scopes<'a>(
        &mut self,
        scopes: impl IntoIterator<Item = ScanScope<'a>>,
        now_ms: i64,
        usage_retention_days: u32,
        snapshot_retention_days: u32,
    ) -> Result<()> {
        let mut scopes = scopes.into_iter().peekable();
        if scopes.peek().is_none() {
            return Ok(());
        }
        let usage_cutoff = usage_cutoff_ms(now_ms, usage_retention_days);
        let snap_cutoff =
            now_ms.saturating_sub(i64::from(snapshot_retention_days.max(8)) * 86_400_000);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for scope in scopes {
            let provider = scope.provider.as_str();
            let removed_usage = tx.execute(
                "DELETE FROM usage_events WHERE provider = ?1 AND scope_key = ?2 AND timestamp_ms < ?3",
                params![provider, scope.key, usage_cutoff],
            )?;
            let removed_snapshots = tx.execute(
                "DELETE FROM quota_snapshots WHERE provider = ?1 AND scope_key = ?2 AND observed_at_ms < ?3",
                params![provider, scope.key, snap_cutoff],
            )?;
            if removed_usage > 0 || removed_snapshots > 0 {
                advance_scan_version(&tx, scope, true)?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn upsert_checkpoints_in_tx(
    tx: &rusqlite::Transaction<'_>,
    scope_key: &str,
    checkpoints: &[ScanCheckpoint],
) -> Result<()> {
    if checkpoints.is_empty() {
        return Ok(());
    }
    let mut stmt = tx.prepare(
        "
        INSERT INTO scan_checkpoints (
            key, provider, scope_key, file_identity, mtime_ms, byte_offset, line_number,
            parser_state_json, updated_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT(key) DO UPDATE SET
            scope_key = excluded.scope_key,
            file_identity = excluded.file_identity,
            mtime_ms = excluded.mtime_ms,
            byte_offset = excluded.byte_offset,
            line_number = excluded.line_number,
            parser_state_json = excluded.parser_state_json,
            updated_at_ms = excluded.updated_at_ms
        ",
    )?;
    for cp in checkpoints {
        stmt.execute(params![
            cp.key,
            cp.provider.as_str(),
            scope_key,
            cp.file_identity,
            cp.mtime_ms,
            cp.byte_offset as i64,
            cp.line_number as i64,
            cp.parser_state_json,
            cp.updated_at_ms,
        ])?;
    }
    Ok(())
}
