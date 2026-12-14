use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::forecast::current_weekly_epoch_plan_tier;
use crate::model::ProviderId;
use crate::providers::{log_checkpoint_key, normalize_prefix_path};

use super::scan::advance_scan_version;
use super::{quota_snapshot_from_row, Ledger, DEFAULT_SCOPE_KEY, QUOTA_SNAPSHOT_COLUMNS};

const SCOPED_SCHEMA_VERSION: &str = "scoped_schema_v1";

// Partial indexes normally contain no rows. They also detect legacy data
// imported after an upgrade, without row triggers on the scan hot path.
const OLD_ID: &str = "scope_key NOT IN ('default', 'legacy-ambiguous')
    AND ((provider = 'codex' AND substr(id,1,4) = 'cdx:')
      OR (provider = 'antigravity' AND substr(id,1,4) = 'agy:'))
    AND substr(id,5,length(scope_key)+1) <> (scope_key || ':')";
const OLD_TITLE: &str = "provider = 'antigravity' AND session_title IS NOT NULL";
const OLD_STATE: &str = r#"provider = 'antigravity' AND (
    instr(parser_state_json, '"title"') > 0
    OR instr(replace(parser_state_json, '"sessionTitle":null', ''), '"sessionTitle"') > 0
    OR instr(replace(parser_state_json, '"session_title":null', ''), '"session_title"') > 0)"#;

impl Ledger {
    pub(super) fn init_schema(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS usage_events (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                scope_key TEXT NOT NULL DEFAULT 'default',
                source TEXT NOT NULL,
                session_id TEXT NOT NULL,
                session_title TEXT,
                timestamp_ms INTEGER NOT NULL,
                model TEXT NOT NULL,
                service_tier TEXT NOT NULL,
                uncached_input_tokens INTEGER NOT NULL,
                cache_read_tokens INTEGER NOT NULL,
                cache_write_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL,
                duration_ms REAL,
                output_duration_ms REAL,
                response_end_ms INTEGER,
                response_received_at_ms INTEGER,
                limit_ids_json TEXT NOT NULL,
                source_path TEXT NOT NULL,
                source_line INTEGER NOT NULL
            ) STRICT;

            CREATE TABLE IF NOT EXISTS quota_snapshots (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                scope_key TEXT NOT NULL DEFAULT 'default',
                bucket_id TEXT NOT NULL,
                bucket_label TEXT,
                bucket_kind TEXT NOT NULL,
                source_kind TEXT NOT NULL,
                is_account_primary INTEGER NOT NULL,
                plan_tier TEXT,
                window_kind TEXT NOT NULL,
                window_duration_mins INTEGER,
                used_percent REAL,
                reset_at_ms INTEGER,
                disabled INTEGER NOT NULL DEFAULT 0,
                observed_at_ms INTEGER NOT NULL,
                source_path TEXT
            ) STRICT;

            CREATE TABLE IF NOT EXISTS weekly_cycle_archive (
                provider TEXT NOT NULL,
                scope_key TEXT NOT NULL DEFAULT 'default',
                bucket_id TEXT NOT NULL,
                plan_tier TEXT NOT NULL DEFAULT '',
                cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL,
                max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL,
                cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL,
                inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER,
                updated_at_ms INTEGER NOT NULL,
                window_mode TEXT NOT NULL DEFAULT 'fixed',
                used_total_tokens INTEGER,
                inferred_full_week_total_tokens INTEGER,
                requests INTEGER,
                used_uncached_input_tokens INTEGER,
                used_cache_read_tokens INTEGER,
                used_cache_write_tokens INTEGER,
                used_output_tokens INTEGER,
                used_reasoning_tokens INTEGER,
                models_json TEXT,
                PRIMARY KEY (provider, scope_key, bucket_id, plan_tier, cycle_start_ms)
            ) STRICT;

            CREATE TABLE IF NOT EXISTS scan_checkpoints (
                key TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                scope_key TEXT NOT NULL DEFAULT 'default',
                file_identity TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL,
                byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL,
                parser_state_json TEXT,
                updated_at_ms INTEGER NOT NULL
            ) STRICT;

            CREATE TABLE IF NOT EXISTS scan_scope_versions (
                provider TEXT NOT NULL,
                scope_key TEXT NOT NULL,
                generation INTEGER NOT NULL,
                data_generation INTEGER NOT NULL,
                PRIMARY KEY (provider, scope_key)
            ) STRICT;

            CREATE TABLE IF NOT EXISTS ledger_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            ) STRICT;

            CREATE TABLE IF NOT EXISTS alert_deliveries (
                dedup_key TEXT PRIMARY KEY,
                delivered_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )?;

        self.ensure_scope_key_migrations()?;
        self.ensure_weekly_archive_token_columns()?;
        self.conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_usage_provider_scope_time
                ON usage_events(provider, scope_key, timestamp_ms);
            CREATE INDEX IF NOT EXISTS idx_usage_provider_scope_source
                ON usage_events(provider, scope_key, source_path);
            CREATE INDEX IF NOT EXISTS idx_usage_provider_scope_session_time
                ON usage_events(provider, scope_key, session_id, timestamp_ms DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_quota_provider_scope_time
                ON quota_snapshots(provider, scope_key, observed_at_ms);
            CREATE INDEX IF NOT EXISTS idx_quota_provider_scope_source
                ON quota_snapshots(provider, scope_key, source_path);
            CREATE INDEX IF NOT EXISTS idx_checkpoints_provider_scope
                ON scan_checkpoints(provider, scope_key);
            ",
        )?;
        self.repair_legacy_rows()?;
        self.quarantine_partially_migrated_default_shared_rows()?;
        self.backfill_empty_archive_plan_tiers()?;
        Ok(())
    }

    /// Migrates pre-scoping / pre-`plan_tier`-PK ledger tables cleanly if an older ledger exists.
    fn ensure_scope_key_migrations(&mut self) -> Result<()> {
        if has_ledger_meta(&self.conn, SCOPED_SCHEMA_VERSION)? {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if has_ledger_meta(&tx, SCOPED_SCHEMA_VERSION)? {
            return Ok(());
        }
        for table in ["usage_events", "quota_snapshots", "scan_checkpoints"] {
            if table_column_pk(&tx, table, "scope_key")?.is_none() {
                tx.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN scope_key TEXT NOT NULL DEFAULT 'default';"
                ))?;
            }
        }
        if table_column_pk(&tx, "quota_snapshots", "source_path")?.is_none() {
            tx.execute_batch("ALTER TABLE quota_snapshots ADD COLUMN source_path TEXT;")?;
        }

        let has_scope = table_column_pk(&tx, "weekly_cycle_archive", "scope_key")?.is_some();
        let has_mode = table_column_pk(&tx, "weekly_cycle_archive", "window_mode")?.is_some();
        let plan_pk = table_column_pk(&tx, "weekly_cycle_archive", "plan_tier")?;

        if !has_scope || !has_mode || !plan_pk.is_some_and(|pk| pk > 0) {
            let scope_expr = if has_scope { "scope_key" } else { "'default'" };
            let mode_expr = if has_mode {
                "COALESCE(NULLIF(TRIM(window_mode), ''), 'fixed')"
            } else {
                "'fixed'"
            };
            let plan_expr = if plan_pk.is_some() {
                "COALESCE(LOWER(TRIM(plan_tier)), '')"
            } else {
                "''"
            };
            tx.execute_batch(&format!(
                "
                ALTER TABLE weekly_cycle_archive RENAME TO weekly_cycle_archive_old;
                CREATE TABLE weekly_cycle_archive (
                    provider TEXT NOT NULL,
                    scope_key TEXT NOT NULL DEFAULT 'default',
                    bucket_id TEXT NOT NULL,
                    plan_tier TEXT NOT NULL DEFAULT '',
                    cycle_start_ms INTEGER NOT NULL,
                    cycle_end_ms INTEGER NOT NULL,
                    max_used_percent REAL NOT NULL,
                    used_input_tokens INTEGER NOT NULL,
                    cache_hit_rate_pct REAL NOT NULL,
                    used_cost_usd REAL NOT NULL,
                    inferred_full_week_usd REAL,
                    inferred_full_week_input_tokens INTEGER,
                    updated_at_ms INTEGER NOT NULL,
                    window_mode TEXT NOT NULL DEFAULT 'fixed',
                    PRIMARY KEY (provider, scope_key, bucket_id, plan_tier, cycle_start_ms)
                ) STRICT;
                INSERT OR REPLACE INTO weekly_cycle_archive (
                    provider, scope_key, bucket_id, plan_tier, cycle_start_ms, cycle_end_ms,
                    max_used_percent, used_input_tokens, cache_hit_rate_pct,
                    used_cost_usd, inferred_full_week_usd, inferred_full_week_input_tokens,
                    updated_at_ms, window_mode
                )
                SELECT provider, {scope_expr}, bucket_id, {plan_expr}, cycle_start_ms, cycle_end_ms,
                       max_used_percent, used_input_tokens, cache_hit_rate_pct,
                       used_cost_usd, inferred_full_week_usd, inferred_full_week_input_tokens,
                       updated_at_ms, {mode_expr}
                FROM weekly_cycle_archive_old;
                DROP TABLE weekly_cycle_archive_old;
                "
            ))?;
        } else {
            tx.execute(
                "UPDATE OR IGNORE weekly_cycle_archive
                 SET plan_tier = LOWER(TRIM(plan_tier))
                 WHERE plan_tier != LOWER(TRIM(plan_tier))",
                [],
            )?;
        }
        tx.execute(
            "INSERT INTO ledger_meta (key, value) VALUES (?1, '1')",
            params![SCOPED_SCHEMA_VERSION],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Idempotently adds atomic token/request/model-share columns to `weekly_cycle_archive`.
    fn ensure_weekly_archive_token_columns(&mut self) -> Result<()> {
        const EXTRA_COLUMNS: &[(&str, &str)] = &[
            ("used_total_tokens", "INTEGER"),
            ("inferred_full_week_total_tokens", "INTEGER"),
            ("requests", "INTEGER"),
            ("used_uncached_input_tokens", "INTEGER"),
            ("used_cache_read_tokens", "INTEGER"),
            ("used_cache_write_tokens", "INTEGER"),
            ("used_output_tokens", "INTEGER"),
            ("used_reasoning_tokens", "INTEGER"),
            ("models_json", "TEXT"),
        ];
        let existing = self
            .conn
            .prepare("SELECT name FROM pragma_table_info('weekly_cycle_archive')")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        if EXTRA_COLUMNS.iter().all(|(col, _)| existing.contains(*col)) {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (col, sql_ty) in EXTRA_COLUMNS {
            if table_column_pk(&tx, "weekly_cycle_archive", col)?.is_none() {
                tx.execute_batch(&format!(
                    "ALTER TABLE weekly_cycle_archive ADD COLUMN {col} {sql_ty};"
                ))?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Older binaries can still write the same database. Only legacy-shaped
    /// inserts/updates invalidate the marker, even after a downgrade or import.
    fn repair_legacy_rows(&mut self) -> Result<()> {
        let mut dirty = false;
        for (index, table, predicate) in [
            ("idx_legacy_event_id", "usage_events", OLD_ID),
            ("idx_legacy_snapshot_id", "quota_snapshots", OLD_ID),
            ("idx_legacy_title", "usage_events", OLD_TITLE),
            ("idx_legacy_state", "scan_checkpoints", OLD_STATE),
        ] {
            self.conn.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS {index} ON {table}(provider) WHERE {predicate}"
            ))?;
            if !dirty {
                dirty = self.conn.query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM {table} INDEXED BY {index} WHERE {predicate})"
                    ),
                    [],
                    |row| row.get(0),
                )?;
            }
        }
        if !dirty {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::scrub_legacy_antigravity_prompt_titles(&tx)?;
        Self::heal_unscoped_ids_in_scoped_rows(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Idempotently repairs legacy unscoped IDs (`cdx:<hash>`, `cdx:q:<hash>`, `agy:<conv>:...`)
    /// that were already moved into a scoped `scope_key` by an earlier migration revision.
    /// Runs independently of whether `'default'` still has rows: if the canonical scoped ID
    /// already exists (e.g., from scanning `archived_sessions`), the obsolete duplicate is deleted;
    /// otherwise the row is re-keyed in place so future archived scans deduplicate cleanly.
    fn heal_unscoped_ids_in_scoped_rows(tx: &Connection) -> Result<()> {
        let load_legacy = |table: &str| -> rusqlite::Result<Vec<(String, String, String)>> {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, provider, scope_key FROM {table} WHERE {OLD_ID}"
            ))?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect()
        };
        let legacy_ev_rows = load_legacy("usage_events")?;
        let legacy_snap_rows = load_legacy("quota_snapshots")?;

        if legacy_ev_rows.is_empty() && legacy_snap_rows.is_empty() {
            return Ok(());
        }

        {
            let mut has_ev = tx.prepare("SELECT 1 FROM usage_events WHERE id = ?1")?;
            let mut del_ev = tx.prepare("DELETE FROM usage_events WHERE id = ?1")?;
            let mut upd_ev = tx.prepare("UPDATE usage_events SET id = ?1 WHERE id = ?2")?;

            for (old_id, prov_str, scope_key) in legacy_ev_rows {
                let Some(provider) = ProviderId::from_db(&prov_str) else {
                    continue;
                };
                if let Some(new_id) = rekey_legacy_event_id(provider, &scope_key, &old_id) {
                    let exists = has_ev
                        .query_row(params![&new_id], |_| Ok(()))
                        .optional()?
                        .is_some();
                    if exists {
                        del_ev.execute(params![&old_id])?;
                    } else {
                        upd_ev.execute(params![&new_id, &old_id])?;
                    }
                }
            }

            let mut has_snap = tx.prepare("SELECT 1 FROM quota_snapshots WHERE id = ?1")?;
            let mut del_snap = tx.prepare("DELETE FROM quota_snapshots WHERE id = ?1")?;
            let mut upd_snap = tx.prepare("UPDATE quota_snapshots SET id = ?1 WHERE id = ?2")?;

            for (old_id, prov_str, scope_key) in legacy_snap_rows {
                let Some(provider) = ProviderId::from_db(&prov_str) else {
                    continue;
                };
                if let Some(new_id) = rekey_legacy_snapshot_id(provider, &scope_key, &old_id) {
                    let exists = has_snap
                        .query_row(params![&new_id], |_| Ok(()))
                        .optional()?
                        .is_some();
                    if exists {
                        del_snap.execute(params![&old_id])?;
                    } else {
                        upd_snap.execute(params![&new_id, &old_id])?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Detects legacy ledgers that were already partially migrated by an earlier build (where
    /// directory A's rows were moved into its own `scope_key`, while unattributable `default`
    /// quotas/archives and directory B's rows were left behind in `'default'`) and immediately
    /// quarantines all unattributable `'default'` rows into `'legacy-ambiguous'` so B can NEVER
    /// steal A's leftover quotas or archives.
    ///
    /// Clean pre-scoping ledgers opened for the first time have zero non-`'default'` scopes and
    /// are marked `legacy_default_clean_<provider> = 1`, so opening clean directory B before
    /// directory A on a single-directory legacy ledger still preserves A's legacy quotas/archives.
    fn quarantine_partially_migrated_default_shared_rows(&mut self) -> Result<()> {
        for prov in ["antigravity", "codex"] {
            let meta_key = format!("legacy_default_clean_{prov}");
            if !scope_has_rows(&self.conn, prov, DEFAULT_SCOPE_KEY)?
                && !has_ledger_meta(&self.conn, &meta_key)?
            {
                continue;
            }
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !scope_has_rows(&tx, prov, DEFAULT_SCOPE_KEY)? {
                tx.execute("DELETE FROM ledger_meta WHERE key = ?1", params![&meta_key])?;
                tx.commit()?;
                continue;
            }

            let has_ambiguous = scope_has_rows(&tx, prov, "legacy-ambiguous")?;
            let has_other_scope: bool = tx.query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM usage_events WHERE provider = ?1 AND scope_key NOT IN ('default', 'legacy-ambiguous')
                    UNION ALL
                    SELECT 1 FROM quota_snapshots WHERE provider = ?1 AND scope_key NOT IN ('default', 'legacy-ambiguous')
                    UNION ALL
                    SELECT 1 FROM weekly_cycle_archive WHERE provider = ?1 AND scope_key NOT IN ('default', 'legacy-ambiguous')
                    UNION ALL
                    SELECT 1 FROM scan_checkpoints WHERE provider = ?1 AND scope_key NOT IN ('default', 'legacy-ambiguous')
                )",
                params![prov],
                |r| r.get::<_, i64>(0),
            )? != 0;

            let meta_clean: bool = tx
                .query_row(
                    "SELECT value FROM ledger_meta WHERE key = ?1",
                    params![&meta_key],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .as_deref()
                == Some("1");

            if !has_other_scope && !has_ambiguous {
                tx.execute(
                    "INSERT INTO ledger_meta (key, value) VALUES (?1, '1')
                     ON CONFLICT(key) DO NOTHING",
                    params![&meta_key],
                )?;
                tx.commit()?;
                continue;
            }

            if has_ambiguous || !meta_clean {
                let unrooted_ev_ids: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT id, source_path FROM usage_events
                         WHERE provider = ?1 AND scope_key = 'default'",
                    )?;
                    let mapped = stmt
                        .query_map(params![prov], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                        })?
                        .flatten()
                        .filter_map(|(id, src)| (!is_rooted_path_str(&src)).then_some(id))
                        .collect();
                    mapped
                };
                let unrooted_cp_keys: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT key FROM scan_checkpoints
                         WHERE provider = ?1 AND scope_key = 'default'",
                    )?;
                    let mapped = stmt
                        .query_map(params![prov], |r| r.get::<_, String>(0))?
                        .flatten()
                        .filter(|key| {
                            !extract_legacy_checkpoint_path(key).is_some_and(is_rooted_path_str)
                        })
                        .collect();
                    mapped
                };
                let unattributed_snap_ids: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT id, source_path FROM quota_snapshots
                         WHERE provider = ?1 AND scope_key = 'default'",
                    )?;
                    let mapped = stmt
                        .query_map(params![prov], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                        })?
                        .flatten()
                        .filter_map(|(id, src_opt)| {
                            (!src_opt.as_deref().is_some_and(is_rooted_path_str)).then_some(id)
                        })
                        .collect();
                    mapped
                };

                {
                    if !unrooted_ev_ids.is_empty() {
                        let mut upd = tx.prepare(
                            "UPDATE usage_events SET scope_key = 'legacy-ambiguous' WHERE id = ?1",
                        )?;
                        for id in unrooted_ev_ids {
                            upd.execute(params![id])?;
                        }
                    }
                    if !unrooted_cp_keys.is_empty() {
                        let mut del = tx.prepare("DELETE FROM scan_checkpoints WHERE key = ?1")?;
                        for key in unrooted_cp_keys {
                            del.execute(params![key])?;
                        }
                    }
                    if !unattributed_snap_ids.is_empty() {
                        let mut upd = tx.prepare(
                            "UPDATE quota_snapshots SET scope_key = 'legacy-ambiguous' WHERE id = ?1",
                        )?;
                        for id in unattributed_snap_ids {
                            upd.execute(params![id])?;
                        }
                    }
                    move_legacy_weekly_cycles(&tx, prov, "legacy-ambiguous")?;
                    tx.execute("DELETE FROM ledger_meta WHERE key = ?1", params![&meta_key])?;
                }
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// Upgrades the path keys of one active scope. A completed version is persisted with
    /// the converted rows; unresolved relative paths can be retried when their roots return.
    pub fn normalize_scope_paths_and_checkpoints(
        &mut self,
        provider: ProviderId,
        scope_key: &str,
        active_roots: &[PathBuf],
    ) -> Result<()> {
        if matches!(scope_key, DEFAULT_SCOPE_KEY | "legacy-ambiguous") || active_roots.is_empty() {
            return Ok(());
        }
        let prov = provider.as_str();
        let version = scope_path_migration_key(prov, scope_key);
        if has_ledger_meta(&self.conn, &version)? {
            return Ok(());
        }

        let norm_roots: Vec<_> = active_roots
            .iter()
            .map(|p| normalize_prefix_path(p))
            .collect();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if has_ledger_meta(&tx, &version)? {
            return Ok(());
        }
        let previous_changes = tx.total_changes();
        let mut resolved = HashMap::new();
        let mut resolve = |raw: &str| {
            resolved
                .entry(raw.to_owned())
                .or_insert_with(|| {
                    canonicalize_scoped_path_str(raw, provider, active_roots, &norm_roots)
                })
                .clone()
        };
        let mut complete = true;
        let mut migrated_paths = HashSet::new();
        for table in ["usage_events", "quota_snapshots"] {
            let mut distinct = tx.prepare(&format!(
                "SELECT DISTINCT source_path FROM {table}
                 WHERE provider = ?1 AND scope_key = ?2 AND source_path IS NOT NULL",
            ))?;
            let paths = distinct
                .query_map(params![prov, scope_key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut update = tx.prepare(&format!(
                "UPDATE {table} SET source_path = ?1
                 WHERE provider = ?2 AND scope_key = ?3 AND source_path = ?4",
            ))?;
            for raw in paths {
                let Some(canonical) = resolve(&raw) else {
                    complete = false;
                    continue;
                };
                if canonical != raw {
                    update.execute(params![&canonical, prov, scope_key, raw])?;
                    migrated_paths.insert(canonical);
                }
            }
        }

        {
            let mut checkpoints = tx.prepare(
                "SELECT key, file_identity FROM scan_checkpoints WHERE provider = ?1 AND scope_key = ?2",
            )?;
            let rows = checkpoints
                .query_map(params![prov, scope_key], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut existing_keys: HashSet<_> = rows.iter().map(|(key, _)| key.clone()).collect();
            let mut invalidate: HashSet<_> = migrated_paths
                .into_iter()
                .map(|path| log_checkpoint_key(provider, scope_key, &path))
                .filter(|key| existing_keys.contains(key))
                .collect();
            let mut delete = tx.prepare("DELETE FROM scan_checkpoints WHERE key = ?1")?;
            let mut update = tx.prepare(
                "UPDATE scan_checkpoints SET key = ?1, file_identity = ?2 WHERE key = ?3",
            )?;
            for (old_key, old_identity) in rows {
                let Some((prefix, raw)) =
                    split_scoped_checkpoint_key(provider, scope_key, &old_key)
                else {
                    continue;
                };
                let Some(path) = resolve(raw) else {
                    complete = false;
                    continue;
                };
                let new_key = format!("{prefix}{path}");
                if old_key != new_key && existing_keys.contains(&new_key) {
                    delete.execute(params![&old_key])?;
                    existing_keys.remove(&old_key);
                    invalidate.insert(new_key);
                    continue;
                }
                // A legacy identity stores the same path and the file creation stamp.
                let new_identity = old_identity
                    .rsplit_once(':')
                    .filter(|(identity_path, created)| {
                        *identity_path == raw
                            && !created.is_empty()
                            && created.bytes().all(|b| b.is_ascii_digit())
                    })
                    .map(|(_, created)| format!("{path}:{created}"))
                    .unwrap_or_else(|| old_identity.clone());
                if new_key != old_key || new_identity != old_identity {
                    update.execute(params![&new_key, new_identity, &old_key])?;
                    existing_keys.remove(&old_key);
                    existing_keys.insert(new_key);
                }
            }
            let mut invalidate_checkpoint = tx.prepare(
                "UPDATE scan_checkpoints SET file_identity = '', mtime_ms = 0, byte_offset = 0,
                 line_number = 0, parser_state_json = NULL WHERE key = ?1",
            )?;
            for key in invalidate {
                invalidate_checkpoint.execute(params![key])?;
            }
        }
        if tx.total_changes() > previous_changes {
            advance_scan_version(
                &tx,
                super::ScanScope {
                    provider,
                    key: scope_key,
                },
                true,
            )?;
        }
        if complete {
            tx.execute(
                "INSERT INTO ledger_meta (key, value) VALUES (?1, '1')",
                params![version],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Reuses live aggregation's plan inference for unlabeled archives from older ledgers.
    fn backfill_empty_archive_plan_tiers(&mut self) -> Result<()> {
        let has_unlabeled: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM weekly_cycle_archive
             WHERE plan_tier = '' AND scope_key != 'legacy-ambiguous')",
            [],
            |row| row.get(0),
        )?;
        if !has_unlabeled {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let candidates: Vec<(String, String, String, i64, i64, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT provider, scope_key, bucket_id, cycle_start_ms, cycle_end_ms, updated_at_ms, window_mode
                 FROM weekly_cycle_archive
                 WHERE plan_tier = '' AND scope_key != 'legacy-ambiguous'",
            )?;
            let mapped = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                })?
                .flatten()
                .collect();
            mapped
        };
        {
            let mut evidence = tx.prepare(&format!(
                "SELECT {QUOTA_SNAPSHOT_COLUMNS} FROM quota_snapshots
                 WHERE provider = ?1 AND scope_key = ?2 AND bucket_id = ?3
                   AND window_kind = 'weekly'
                   AND observed_at_ms >= ?4 AND observed_at_ms < ?5
                   AND observed_at_ms <= ?6
                 ORDER BY observed_at_ms, id",
            ))?;
            let mut has_typed = tx.prepare(
                "SELECT 1 FROM weekly_cycle_archive
                 WHERE provider = ?1 AND scope_key = ?2 AND bucket_id = ?3
                   AND plan_tier = ?4 AND cycle_start_ms = ?5",
            )?;
            let mut del_empty = tx.prepare(
                "DELETE FROM weekly_cycle_archive
                 WHERE provider = ?1 AND scope_key = ?2 AND bucket_id = ?3
                   AND plan_tier = '' AND cycle_start_ms = ?4",
            )?;
            let mut upd_plan = tx.prepare(
                "UPDATE weekly_cycle_archive SET plan_tier = ?1
                 WHERE provider = ?2 AND scope_key = ?3 AND bucket_id = ?4
                   AND plan_tier = '' AND cycle_start_ms = ?5",
            )?;

            for (
                provider,
                scope_key,
                bucket_id,
                cycle_start_ms,
                cycle_end_ms,
                updated_at_ms,
                window_mode,
            ) in candidates
            {
                let snapshots = evidence
                    .query_map(
                        params![
                            &provider,
                            &scope_key,
                            &bucket_id,
                            cycle_start_ms,
                            cycle_end_ms,
                            updated_at_ms
                        ],
                        quota_snapshot_from_row,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let snapshots: Vec<_> = snapshots.iter().collect();
                let Some(inferred) = current_weekly_epoch_plan_tier(
                    &snapshots,
                    cycle_start_ms,
                    cycle_end_ms,
                    window_mode == "rolling",
                ) else {
                    continue;
                };
                let already_typed = has_typed
                    .query_row(
                        params![&provider, &scope_key, &bucket_id, inferred, cycle_start_ms],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if already_typed {
                    del_empty.execute(params![
                        &provider,
                        &scope_key,
                        &bucket_id,
                        cycle_start_ms
                    ])?;
                } else {
                    upd_plan.execute(params![
                        inferred,
                        &provider,
                        &scope_key,
                        &bucket_id,
                        cycle_start_ms
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Permanently scrubs any legacy Antigravity `USER_INPUT` prompt titles persisted by older
    /// schema versions in `usage_events.session_title` and anywhere inside
    /// `scan_checkpoints.parser_state_json` (including nested `pending_timing.event.sessionTitle`).
    fn scrub_legacy_antigravity_prompt_titles(conn: &Connection) -> Result<()> {
        conn.execute(
            &format!("UPDATE usage_events SET session_title = NULL WHERE {OLD_TITLE}"),
            [],
        )?;

        let mut stmt = conn.prepare(&format!(
            "SELECT key, parser_state_json FROM scan_checkpoints WHERE {OLD_STATE}"
        ))?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        if !rows.is_empty() {
            let mut upd =
                conn.prepare("UPDATE scan_checkpoints SET parser_state_json = ?1 WHERE key = ?2")?;
            for (key, raw) in rows {
                let cleaned = match serde_json::from_str::<serde_json::Value>(&raw) {
                    Ok(mut v) => {
                        if scrub_prompt_titles_in_json(&mut v) {
                            serde_json::to_string(&v).ok()
                        } else {
                            continue;
                        }
                    }
                    Err(_) => None,
                };
                upd.execute(params![cleaned, key])?;
            }
        }
        Ok(())
    }

    /// Adopts legacy pre-scoping (`scope_key = 'default'`) history into the active provider scope
    /// on upgrade strictly by directory ownership:
    /// - Never lets directory B claim deleted logs or quotas belonging to directory A.
    /// - Deletes legacy rows for still-existing files in `active_roots` before scoped rescan (zero double count).
    /// - Preserves legacy rows for already-deleted files belonging to `active_roots`.
    pub fn adopt_legacy_default_scope(
        &mut self,
        provider: ProviderId,
        target_scope_key: &str,
        active_roots: &[PathBuf],
        is_default_location: bool,
    ) -> Result<bool> {
        if target_scope_key == DEFAULT_SCOPE_KEY {
            return Ok(false);
        }
        let prov = provider.as_str();
        if !scope_has_rows(&self.conn, prov, DEFAULT_SCOPE_KEY)? {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !scope_has_rows(&tx, prov, DEFAULT_SCOPE_KEY)? {
            return Ok(false);
        }

        let norm_roots: Vec<String> = active_roots
            .iter()
            .map(|p| normalize_prefix_path(p))
            .filter(|s| !s.is_empty())
            .collect();
        let matches_active_root = |src: &str| -> bool {
            let norm_src = normalize_prefix_path(Path::new(src));
            norm_roots.iter().any(|root| {
                norm_src == *root
                    || norm_src
                        .strip_prefix(root.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        };

        let legacy_events: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, source_path FROM usage_events WHERE provider = ?1 AND scope_key = 'default'",
            )?;
            let mapped = stmt
                .query_map(params![prov], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .flatten()
                .collect();
            mapped
        };

        let legacy_checkpoints: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT key FROM scan_checkpoints WHERE provider = ?1 AND scope_key = 'default'",
            )?;
            let mapped = stmt
                .query_map(params![prov], |r| r.get::<_, String>(0))?
                .flatten()
                .collect();
            mapped
        };

        let legacy_snaps: Vec<(String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT id, source_path FROM quota_snapshots WHERE provider = ?1 AND scope_key = 'default'",
            )?;
            let mapped = stmt
                .query_map(params![prov], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })?
                .flatten()
                .collect();
            mapped
        };

        // Check `is_rooted_path_str` BEFORE `matches_active_root` so relative paths are NEVER
        // resolved against arbitrary `std::env::current_dir()`!
        let mut matching_active_events = Vec::new();
        let mut other_rooted_events = Vec::new();
        let mut unrooted_events = Vec::new();
        for (id, src) in legacy_events {
            if !is_rooted_path_str(&src) {
                unrooted_events.push((id, src));
            } else if matches_active_root(&src) {
                matching_active_events.push((id, src));
            } else {
                other_rooted_events.push((id, src));
            }
        }

        let mut matching_active_cps = Vec::new();
        let mut other_rooted_cps = Vec::new();
        let mut unrooted_cps = Vec::new();
        for key in legacy_checkpoints {
            match extract_legacy_checkpoint_path(&key) {
                Some(p) if is_rooted_path_str(p) => {
                    if matches_active_root(p) {
                        matching_active_cps.push(key);
                    } else {
                        other_rooted_cps.push(key);
                    }
                }
                _ => unrooted_cps.push(key),
            }
        }

        let mut matching_active_snaps = Vec::new();
        let mut other_rooted_snaps = Vec::new();
        let mut unrooted_snaps = Vec::new();
        let mut unattributed_snaps = Vec::new();
        for (id, src_opt) in legacy_snaps {
            match src_opt.as_deref() {
                Some(p) if is_rooted_path_str(p) => {
                    if matches_active_root(p) {
                        matching_active_snaps.push((id, src_opt));
                    } else {
                        other_rooted_snaps.push((id, src_opt));
                    }
                }
                Some(p) if !p.trim().is_empty() => unrooted_snaps.push(id),
                _ => unattributed_snaps.push(id),
            }
        }

        let has_prior_ambiguous = scope_has_rows(&tx, prov, "legacy-ambiguous")?;

        let has_active_evidence = !matching_active_events.is_empty()
            || !matching_active_cps.is_empty()
            || !matching_active_snaps.is_empty();
        let has_other_dir_evidence = !other_rooted_events.is_empty()
            || !other_rooted_cps.is_empty()
            || !other_rooted_snaps.is_empty();
        // Relative/unrooted paths cannot be proven to belong to `active_roots` (they may come
        // from another directory B scanned via a relative path!), so treat their presence just
        // like multi-directory ambiguity: never let A or default steal unrooted/shared history.
        let has_unrooted_evidence =
            !unrooted_events.is_empty() || !unrooted_cps.is_empty() || !unrooted_snaps.is_empty();
        let is_mixed_legacy_ledger = has_active_evidence
            && (has_other_dir_evidence || has_unrooted_evidence || has_prior_ambiguous);
        let adopt_shared_tables = (has_active_evidence
            && !has_other_dir_evidence
            && !has_unrooted_evidence
            && !has_prior_ambiguous)
            || (is_default_location
                && !has_other_dir_evidence
                && !has_unrooted_evidence
                && !has_prior_ambiguous);

        if !has_active_evidence && !adopt_shared_tables {
            return Ok(false);
        }

        {
            let mut del_ev = tx.prepare("DELETE FROM usage_events WHERE id = ?1")?;
            let mut has_ev_id = tx.prepare("SELECT 1 FROM usage_events WHERE id = ?1")?;
            let mut upd_ev_rekey =
                tx.prepare("UPDATE usage_events SET id = ?1, scope_key = ?2 WHERE id = ?3")?;
            let mut upd_ev_scope =
                tx.prepare("UPDATE usage_events SET scope_key = ?1 WHERE id = ?2")?;
            let mut del_cp = tx.prepare("DELETE FROM scan_checkpoints WHERE key = ?1")?;
            let mut del_snap = tx.prepare("DELETE FROM quota_snapshots WHERE id = ?1")?;
            let mut has_snap = tx.prepare("SELECT 1 FROM quota_snapshots WHERE id = ?1")?;
            let mut upd_snap_rekey =
                tx.prepare("UPDATE quota_snapshots SET id = ?1, scope_key = ?2 WHERE id = ?3")?;
            let mut upd_snap_scope =
                tx.prepare("UPDATE quota_snapshots SET scope_key = ?1 WHERE id = ?2")?;

            let migrate_event_row = |old_id: &str,
                                     src: &str,
                                     del_ev: &mut rusqlite::Statement<'_>,
                                     has_ev_id: &mut rusqlite::Statement<'_>,
                                     upd_ev_rekey: &mut rusqlite::Statement<'_>,
                                     upd_ev_scope: &mut rusqlite::Statement<'_>|
             -> Result<()> {
                if is_rooted_path_str(src) && Path::new(src).is_file() {
                    del_ev.execute(params![old_id])?;
                    return Ok(());
                }
                // Re-key legacy unscoped ID (`cdx:<hash>` -> `cdx:<scope>:<hash>`,
                // `agy:<rest>` -> `agy:<scope>:<rest>`) so files moved to `archived_sessions/`
                // deduplicate seamlessly on `ON CONFLICT(id)` instead of double-counting!
                if let Some(new_id) = rekey_legacy_event_id(provider, target_scope_key, old_id) {
                    let already_exists = has_ev_id
                        .query_row(params![&new_id], |_| Ok(()))
                        .optional()?
                        .is_some();
                    if already_exists {
                        del_ev.execute(params![old_id])?;
                    } else {
                        upd_ev_rekey.execute(params![new_id, target_scope_key, old_id])?;
                    }
                } else {
                    upd_ev_scope.execute(params![target_scope_key, old_id])?;
                }
                Ok(())
            };

            let migrate_snap_row = |old_id: &str,
                                    src_opt: Option<&str>,
                                    del_snap: &mut rusqlite::Statement<'_>,
                                    has_snap: &mut rusqlite::Statement<'_>,
                                    upd_snap_rekey: &mut rusqlite::Statement<'_>,
                                    upd_snap_scope: &mut rusqlite::Statement<'_>|
             -> Result<()> {
                if src_opt.is_some_and(|p| is_rooted_path_str(p) && Path::new(p).is_file()) {
                    del_snap.execute(params![old_id])?;
                    return Ok(());
                }
                if let Some(new_id) = rekey_legacy_snapshot_id(provider, target_scope_key, old_id) {
                    let exists = has_snap
                        .query_row(params![&new_id], |_| Ok(()))
                        .optional()?
                        .is_some();
                    if exists {
                        del_snap.execute(params![old_id])?;
                    } else {
                        upd_snap_rekey.execute(params![new_id, target_scope_key, old_id])?;
                    }
                } else {
                    upd_snap_scope.execute(params![target_scope_key, old_id])?;
                }
                Ok(())
            };

            // Events, checkpoints, and snapshots unmistakably rooted inside `active_roots`:
            for (id, src) in &matching_active_events {
                migrate_event_row(
                    id,
                    src,
                    &mut del_ev,
                    &mut has_ev_id,
                    &mut upd_ev_rekey,
                    &mut upd_ev_scope,
                )?;
            }
            for key in &matching_active_cps {
                del_cp.execute(params![key])?;
            }
            for (id, src_opt) in &matching_active_snaps {
                migrate_snap_row(
                    id,
                    src_opt.as_deref(),
                    &mut del_snap,
                    &mut has_snap,
                    &mut upd_snap_rekey,
                    &mut upd_snap_scope,
                )?;
            }

            if is_mixed_legacy_ledger {
                // Order-independent COMPLETE quarantine: when a legacy ledger mixed multiple
                // directories (or rooted + relative-path rows) in `'default'`, quarantine ALL
                // unattributable rows (relative-path `usage_events`, unrooted `scan_checkpoints`,
                // unrooted/unattributed `quota_snapshots`, and `weekly_cycle_archive`) out of
                // `'default'` immediately so neither A nor B can steal them regardless of
                // opening order or working directory!
                for (id, _) in &unrooted_events {
                    upd_ev_scope.execute(params!["legacy-ambiguous", id])?;
                }
                for key in &unrooted_cps {
                    del_cp.execute(params![key])?;
                }
                for id in &unrooted_snaps {
                    upd_snap_scope.execute(params!["legacy-ambiguous", id])?;
                }
                for id in &unattributed_snaps {
                    upd_snap_scope.execute(params!["legacy-ambiguous", id])?;
                }
                move_legacy_weekly_cycles(&tx, prov, "legacy-ambiguous")?;
            } else if adopt_shared_tables {
                for old_id in &unattributed_snaps {
                    migrate_snap_row(
                        old_id,
                        None,
                        &mut del_snap,
                        &mut has_snap,
                        &mut upd_snap_rekey,
                        &mut upd_snap_scope,
                    )?;
                }

                move_legacy_weekly_cycles(&tx, prov, target_scope_key)?;
            }
        }
        tx.execute(
            "DELETE FROM ledger_meta WHERE key = ?1",
            params![scope_path_migration_key(prov, target_scope_key)],
        )?;
        if !scope_has_rows(&tx, prov, DEFAULT_SCOPE_KEY)? {
            tx.execute(
                "DELETE FROM ledger_meta WHERE key = ?1",
                params![format!("legacy_default_clean_{prov}")],
            )?;
        }
        advance_scan_version(
            &tx,
            super::ScanScope {
                provider,
                key: target_scope_key,
            },
            true,
        )?;
        tx.commit()?;
        self.backfill_empty_archive_plan_tiers()?;
        Ok(true)
    }
}

fn scrub_prompt_titles_in_json(v: &mut serde_json::Value) -> bool {
    let mut changed = false;
    match v {
        serde_json::Value::Object(map) => {
            if map.remove("title").is_some() {
                changed = true;
            }
            for key in ["sessionTitle", "session_title"] {
                if let Some(val) = map.get_mut(key) {
                    if !val.is_null() {
                        *val = serde_json::Value::Null;
                        changed = true;
                    }
                }
            }
            for val in map.values_mut() {
                if scrub_prompt_titles_in_json(val) {
                    changed = true;
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                if scrub_prompt_titles_in_json(item) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn scope_path_migration_key(provider: &str, scope_key: &str) -> String {
    format!("scope_paths_v1:{provider}:{scope_key}")
}

fn table_column_pk(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT pk FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, column],
        |r| r.get(0),
    )
    .optional()
}

fn scope_has_rows(conn: &Connection, provider: &str, scope: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM usage_events WHERE provider = ?1 AND scope_key = ?2
            UNION ALL
            SELECT 1 FROM quota_snapshots WHERE provider = ?1 AND scope_key = ?2
            UNION ALL
            SELECT 1 FROM weekly_cycle_archive WHERE provider = ?1 AND scope_key = ?2
            UNION ALL
            SELECT 1 FROM scan_checkpoints WHERE provider = ?1 AND scope_key = ?2
        )",
        params![provider, scope],
        |r| r.get(0),
    )
}

fn move_legacy_weekly_cycles(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    target_scope: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO weekly_cycle_archive (
            provider, scope_key, bucket_id, plan_tier, cycle_start_ms, cycle_end_ms,
            max_used_percent, used_input_tokens, cache_hit_rate_pct,
            used_cost_usd, inferred_full_week_usd, inferred_full_week_input_tokens,
            updated_at_ms, window_mode, used_total_tokens, inferred_full_week_total_tokens,
            requests, used_uncached_input_tokens, used_cache_read_tokens,
            used_cache_write_tokens, used_output_tokens, used_reasoning_tokens, models_json
        )
        SELECT provider, ?2, bucket_id, plan_tier, cycle_start_ms, cycle_end_ms,
               max_used_percent, used_input_tokens, cache_hit_rate_pct,
               used_cost_usd, inferred_full_week_usd, inferred_full_week_input_tokens,
               updated_at_ms, window_mode, used_total_tokens, inferred_full_week_total_tokens,
               requests, used_uncached_input_tokens, used_cache_read_tokens,
               used_cache_write_tokens, used_output_tokens, used_reasoning_tokens, models_json
        FROM weekly_cycle_archive
        WHERE provider = ?1 AND scope_key = 'default'
        ON CONFLICT(provider, scope_key, bucket_id, plan_tier, cycle_start_ms) DO NOTHING",
        params![provider, target_scope],
    )?;
    tx.execute(
        "DELETE FROM weekly_cycle_archive WHERE provider = ?1 AND scope_key = 'default'",
        params![provider],
    )?;
    Ok(())
}

fn has_ledger_meta(conn: &Connection, key: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM ledger_meta WHERE key = ?1)",
        params![key],
        |r| r.get(0),
    )
}

fn is_rooted_path_str(src: &str) -> bool {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return false;
    }
    if Path::new(trimmed).is_absolute() || trimmed.starts_with("\\\\") || trimmed.starts_with('/') {
        return true;
    }
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn extract_legacy_checkpoint_path(key: &str) -> Option<&str> {
    key.strip_prefix("cdx:logs2:")
        .or_else(|| key.strip_prefix("cdx:"))
        .or_else(|| key.strip_prefix("agy:"))
}

fn looks_canonical_under_roots(src: &str, norm_roots: &[String]) -> bool {
    if src.is_empty()
        || src.contains('\\')
        || src.starts_with("//?/")
        || src.ends_with('/')
        || src.contains("/./")
        || src.contains("/../")
        || src.ends_with("/.")
        || src.ends_with("/..")
    {
        return false;
    }
    if cfg!(windows) && src.bytes().any(|b| b.is_ascii_uppercase()) {
        return false;
    }
    norm_roots.iter().any(|root| {
        src == root
            || src
                .strip_prefix(root.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn split_scoped_checkpoint_key<'a>(
    provider: ProviderId,
    scope_key: &str,
    key: &'a str,
) -> Option<(&'a str, &'a str)> {
    match provider {
        ProviderId::Codex => {
            let logs2_prefix = format!("cdx:{scope_key}:logs2:");
            if key.starts_with(&logs2_prefix) {
                return Some(key.split_at(logs2_prefix.len()));
            }
            let rollout_prefix = format!("cdx:{scope_key}:");
            if key.starts_with(&rollout_prefix) {
                return Some(key.split_at(rollout_prefix.len()));
            }
            None
        }
        ProviderId::Antigravity => {
            let agy_prefix = format!("agy:{scope_key}:");
            if key.starts_with(&agy_prefix) {
                return Some(key.split_at(agy_prefix.len()));
            }
            None
        }
    }
}

fn clean_relative_components(raw: &str) -> Vec<String> {
    let normalized = raw.trim().replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
            continue;
        }
        parts.push(seg.to_string());
    }
    parts
}

fn is_valid_provider_tail(provider: ProviderId, root: &Path, tail: &[String]) -> bool {
    match provider {
        ProviderId::Codex => {
            (tail.len() >= 2
                && (tail[0].eq_ignore_ascii_case("sessions")
                    || tail[0].eq_ignore_ascii_case("archived_sessions")))
                || (tail.len() == 1 && tail[0].eq_ignore_ascii_case("logs_2.sqlite"))
        }
        ProviderId::Antigravity => {
            if root.join(".system_generated").is_dir() {
                tail.len() >= 3
                    && tail[0].eq_ignore_ascii_case(".system_generated")
                    && tail[1].eq_ignore_ascii_case("logs")
            } else {
                tail.len() >= 4
                    && tail[1].eq_ignore_ascii_case(".system_generated")
                    && tail[2].eq_ignore_ascii_case("logs")
            }
        }
    }
}

fn join_fs_root_and_tail(root: &Path, tail: &[String]) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in tail {
        p.push(part);
    }
    p
}

fn segment_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn resolve_scoped_relative_path(
    raw: &str,
    provider: ProviderId,
    active_roots: &[PathBuf],
    norm_roots: &[String],
) -> Option<String> {
    let rel_parts = clean_relative_components(raw);
    if rel_parts.is_empty() {
        return None;
    }

    // Phase 1: CWD-independent suffix-overlap match against `active_roots`, requiring a valid
    // provider-internal tail (e.g. `sessions/...`, `archived_sessions/...`, `logs_2.sqlite`,
    // `<conv>/.system_generated/logs/...`). Longest root-suffix overlap wins.
    let mut best_k = 0usize;
    let mut best_matches: Vec<(String, bool)> = Vec::new();
    for (root, norm_root) in active_roots.iter().zip(norm_roots.iter()) {
        let root_parts: Vec<&str> = norm_root.split('/').filter(|s| !s.is_empty()).collect();
        let max_k = root_parts.len().min(rel_parts.len().saturating_sub(1));
        for k in (1..=max_k).rev() {
            let suffix = &root_parts[root_parts.len() - k..];
            let prefix_matches = suffix
                .iter()
                .zip(rel_parts.iter().take(k))
                .all(|(r, p)| segment_eq(r, p));
            if !prefix_matches {
                continue;
            }
            let tail = &rel_parts[k..];
            if !is_valid_provider_tail(provider, root, tail) {
                continue;
            }
            let candidate = join_fs_root_and_tail(root, tail);
            let joined = normalize_prefix_path(&candidate);
            let exists = candidate.is_file();
            if k > best_k {
                best_k = k;
                best_matches.clear();
                best_matches.push((joined, exists));
            } else if k == best_k && !best_matches.iter().any(|(p, _)| p == &joined) {
                best_matches.push((joined, exists));
            }
            break;
        }
    }
    if best_matches.len() == 1 {
        return Some(best_matches.remove(0).0);
    }
    if best_matches.len() > 1 {
        let existing: Vec<String> = best_matches
            .into_iter()
            .filter_map(|(p, ex)| ex.then_some(p))
            .collect();
        if existing.len() == 1 {
            return Some(existing.into_iter().next().unwrap());
        }
    }

    // Phase 2: Root-prefix-less relative paths (e.g. from `--codex-home .` or `cliDir = "."`)
    let k0_candidates: Vec<_> = active_roots
        .iter()
        .filter(|root| is_valid_provider_tail(provider, root, &rel_parts))
        .collect();
    let canonical_tail =
        |root: &Path| normalize_prefix_path(&join_fs_root_and_tail(root, &rel_parts));
    if k0_candidates.len() == 1 {
        return Some(canonical_tail(k0_candidates[0]));
    }
    if k0_candidates.len() > 1 {
        let by_file: Vec<String> = k0_candidates
            .iter()
            .filter(|root| join_fs_root_and_tail(root, &rel_parts).is_file())
            .map(|root| canonical_tail(root))
            .collect();
        if by_file.len() == 1 {
            return Some(by_file.into_iter().next().unwrap());
        }
        if provider == ProviderId::Antigravity && rel_parts.len() >= 4 {
            let by_conv_dir: Vec<String> = k0_candidates
                .iter()
                .filter(|root| root.join(&rel_parts[0]).is_dir())
                .map(|root| canonical_tail(root))
                .collect();
            if by_conv_dir.len() == 1 {
                return Some(by_conv_dir.into_iter().next().unwrap());
            }
        }
        let by_existing_root: Vec<String> = k0_candidates
            .iter()
            .filter(|root| root.is_dir())
            .map(|root| canonical_tail(root))
            .collect();
        if by_existing_root.len() == 1 {
            return Some(by_existing_root.into_iter().next().unwrap());
        }
    }

    // Phase 3: Symlink/junction fallback via CWD, accepted ONLY if canonical result lands strictly
    // inside `norm_roots`.
    let cand = normalize_prefix_path(Path::new(raw));
    if looks_canonical_under_roots(&cand, norm_roots) {
        return Some(cand);
    }
    None
}

fn canonicalize_scoped_path_str(
    raw: &str,
    provider: ProviderId,
    active_roots: &[PathBuf],
    norm_roots: &[String],
) -> Option<String> {
    if is_rooted_path_str(raw) {
        Some(normalize_prefix_path(Path::new(raw)))
    } else {
        resolve_scoped_relative_path(raw, provider, active_roots, norm_roots)
    }
}

fn is_generated_scope_key(token: &str) -> bool {
    token.len() == 20
        && (token.starts_with("cdx-") || token.starts_with("agy-"))
        && token[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn rekey_legacy_event_id(
    provider: ProviderId,
    target_scope_key: &str,
    old_id: &str,
) -> Option<String> {
    let prefix = match provider {
        ProviderId::Codex => "cdx:",
        ProviderId::Antigravity => "agy:",
    };
    let rest = old_id.strip_prefix(prefix)?;
    let scoped_prefix = format!("{target_scope_key}:");
    if rest.starts_with(&scoped_prefix) {
        return None;
    }
    if let Some((first, _)) = rest.split_once(':') {
        if is_generated_scope_key(first) {
            return None;
        }
    }
    let rest = rest.strip_prefix("default:").unwrap_or(rest);
    Some(format!("{prefix}{target_scope_key}:{rest}"))
}

fn rekey_legacy_snapshot_id(
    provider: ProviderId,
    target_scope_key: &str,
    old_id: &str,
) -> Option<String> {
    let prefix = match provider {
        ProviderId::Codex => "cdx:",
        ProviderId::Antigravity => "agy:",
    };
    let rest = old_id.strip_prefix(prefix)?;
    let scoped_prefix = format!("{target_scope_key}:");
    if rest.starts_with(&scoped_prefix) {
        return None;
    }
    if let Some((first, _)) = rest.split_once(':') {
        if is_generated_scope_key(first) {
            return None;
        }
    }
    let rest = rest.strip_prefix("default:").unwrap_or(rest);
    Some(format!("{prefix}{target_scope_key}:{rest}"))
}
