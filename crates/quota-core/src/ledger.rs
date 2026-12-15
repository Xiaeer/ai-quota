use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension, Row};

use crate::model::{
    ProviderId, QuotaBucketKind, QuotaSnapshot, QuotaSourceKind, ScanCheckpoint, ServiceTier,
    SessionRequestCursor, SessionRequestsPage, UsageEvent, WeeklyCycleRecord, WindowKind,
};
mod migrations;
pub(crate) mod scan;

pub(crate) use scan::{usage_cutoff_ms, ScanBatchChanges, ScanScope};

pub const DEFAULT_SCOPE_KEY: &str = "default";

const SESSION_REQUEST_PAGE_SIZE: usize = 50;
const SELECT_USAGE_EVENTS: &str = "SELECT id, provider, source, session_id, session_title,
    timestamp_ms, model, service_tier, uncached_input_tokens, cache_read_tokens,
    cache_write_tokens, output_tokens, reasoning_tokens, duration_ms, output_duration_ms,
    response_end_ms, response_received_at_ms, limit_ids_json, source_path, source_line
    FROM usage_events";

const QUOTA_SNAPSHOT_COLUMNS: &str =
    "id, provider, bucket_id, bucket_label, bucket_kind, source_kind,
    is_account_primary, plan_tier, window_kind, window_duration_mins, used_percent, reset_at_ms,
    disabled, observed_at_ms, source_path";

pub fn normalize_plan_tier(raw: Option<&str>) -> String {
    raw.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
}

pub struct Ledger {
    conn: Connection,
}

impl Ledger {
    /// Keep the working set of repeated dashboard queries on this connection.
    /// SQLite allocates pages on demand. This does not change the database file.
    pub(crate) fn configure_watcher_cache(&self) -> Result<()> {
        self.conn.pragma_update(None, "cache_size", -32_768)?;
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建账本目录失败: {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("打开 SQLite 账本失败: {}", path.display()))?;
        let mut ledger = Self { conn };
        ledger.init_schema()?;
        Ok(ledger)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("创建内存 SQLite 账本失败")?;
        let mut ledger = Self { conn };
        ledger.init_schema()?;
        Ok(ledger)
    }

    pub fn upsert_usage_events(&mut self, events: &[UsageEvent]) -> Result<usize> {
        self.upsert_usage_events_scoped(DEFAULT_SCOPE_KEY, events)
    }

    pub fn upsert_usage_events_scoped(
        &mut self,
        scope_key: &str,
        events: &[UsageEvent],
    ) -> Result<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let changed = upsert_usage_events_in_tx(&tx, scope_key, events)?;
        tx.commit()?;
        Ok(changed)
    }

    pub fn upsert_quota_snapshots(&mut self, snapshots: &[QuotaSnapshot]) -> Result<usize> {
        self.upsert_quota_snapshots_scoped(DEFAULT_SCOPE_KEY, snapshots)
    }

    pub fn upsert_quota_snapshots_scoped(
        &mut self,
        scope_key: &str,
        snapshots: &[QuotaSnapshot],
    ) -> Result<usize> {
        if snapshots.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let changed = upsert_quota_snapshots_in_tx(&tx, scope_key, snapshots)?;
        tx.commit()?;
        Ok(changed)
    }

    pub fn upsert_weekly_cycle(&mut self, rec: &WeeklyCycleRecord) -> Result<()> {
        self.upsert_weekly_cycle_scoped(DEFAULT_SCOPE_KEY, rec)
    }

    pub fn upsert_weekly_cycle_scoped(
        &mut self,
        scope_key: &str,
        rec: &WeeklyCycleRecord,
    ) -> Result<()> {
        Self::write_weekly_cycle(&self.conn, scope_key, rec)
    }

    pub(crate) fn persist_cycles<'a>(
        &mut self,
        records: impl Iterator<Item = (&'a str, &'a WeeklyCycleRecord)>,
    ) -> Result<()> {
        let mut records = records.peekable();
        if records.peek().is_none() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for (scope, record) in records {
            Self::write_weekly_cycle(&tx, scope, record)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn write_weekly_cycle(
        conn: &Connection,
        scope_key: &str,
        rec: &WeeklyCycleRecord,
    ) -> Result<()> {
        let mode = if rec.window_mode.is_empty() {
            "fixed"
        } else {
            rec.window_mode.as_str()
        };
        let plan_tier = normalize_plan_tier(rec.plan_tier.as_deref());
        let models_json = if rec.models.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&rec.models)?)
        };
        // Replace the whole sample together. The conflict check also protects a higher
        // peak that another connection may have written since projection read the archive.
        conn.execute(
            "
            INSERT INTO weekly_cycle_archive (
                provider, scope_key, bucket_id, plan_tier, cycle_start_ms, cycle_end_ms,
                max_used_percent, used_input_tokens, cache_hit_rate_pct,
                used_cost_usd, inferred_full_week_usd, inferred_full_week_input_tokens,
                updated_at_ms, window_mode, used_total_tokens, inferred_full_week_total_tokens,
                requests, used_uncached_input_tokens, used_cache_read_tokens,
                used_cache_write_tokens, used_output_tokens, used_reasoning_tokens, models_json
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23
            )
            ON CONFLICT(provider, scope_key, bucket_id, plan_tier, cycle_start_ms) DO UPDATE SET
                cycle_end_ms = excluded.cycle_end_ms,
                max_used_percent = excluded.max_used_percent,
                used_input_tokens = excluded.used_input_tokens,
                cache_hit_rate_pct = excluded.cache_hit_rate_pct,
                used_cost_usd = excluded.used_cost_usd,
                inferred_full_week_usd = excluded.inferred_full_week_usd,
                inferred_full_week_input_tokens = excluded.inferred_full_week_input_tokens,
                updated_at_ms = excluded.updated_at_ms,
                window_mode = excluded.window_mode,
                used_total_tokens = excluded.used_total_tokens,
                inferred_full_week_total_tokens = excluded.inferred_full_week_total_tokens,
                requests = excluded.requests,
                used_uncached_input_tokens = excluded.used_uncached_input_tokens,
                used_cache_read_tokens = excluded.used_cache_read_tokens,
                used_cache_write_tokens = excluded.used_cache_write_tokens,
                used_output_tokens = excluded.used_output_tokens,
                used_reasoning_tokens = excluded.used_reasoning_tokens,
                models_json = excluded.models_json
            WHERE excluded.max_used_percent >= weekly_cycle_archive.max_used_percent
            ",
            params![
                rec.provider.as_str(),
                scope_key,
                rec.bucket_id,
                plan_tier,
                rec.cycle_start_ms,
                rec.cycle_end_ms,
                rec.max_used_percent,
                rec.used_input_tokens as i64,
                rec.cache_hit_rate_pct,
                rec.used_cost_usd,
                rec.inferred_full_week_usd,
                rec.inferred_full_week_input_tokens.map(|v| v as i64),
                rec.updated_at_ms,
                mode,
                rec.used_total_tokens.map(|v| v as i64),
                rec.inferred_full_week_total_tokens.map(|v| v as i64),
                rec.requests.map(|v| v as i64),
                rec.used_uncached_input_tokens.map(|v| v as i64),
                rec.used_cache_read_tokens.map(|v| v as i64),
                rec.used_cache_write_tokens.map(|v| v as i64),
                rec.used_output_tokens.map(|v| v as i64),
                rec.used_reasoning_tokens.map(|v| v as i64),
                models_json,
            ],
        )?;
        Ok(())
    }

    pub fn get_checkpoint(&self, key: &str) -> Result<Option<ScanCheckpoint>> {
        self.file_checkpoint(key, 0, 0, None)
    }

    pub(crate) fn file_checkpoint(
        &self,
        key: &str,
        len: u64,
        mtime_ms: i64,
        skip_state_for_identity: Option<&str>,
    ) -> Result<Option<ScanCheckpoint>> {
        self.conn
            .prepare_cached(
                "SELECT key, provider, file_identity, mtime_ms, byte_offset, line_number,
                       CASE WHEN file_identity IS NOT ?2 OR byte_offset != ?3 OR mtime_ms != ?4
                            THEN parser_state_json END,
                       updated_at_ms
                FROM scan_checkpoints WHERE key = ?1",
            )?
            .query_row(
                params![key, skip_state_for_identity, len as i64, mtime_ms],
                |row| {
                    let prov_str: String = row.get(1)?;
                    let provider =
                        ProviderId::from_db(&prov_str).unwrap_or(ProviderId::Antigravity);
                    Ok(ScanCheckpoint {
                        key: row.get(0)?,
                        provider,
                        file_identity: row.get(2)?,
                        mtime_ms: row.get(3)?,
                        byte_offset: row.get::<_, i64>(4)?.max(0) as u64,
                        line_number: row.get::<_, i64>(5)?.max(0) as u64,
                        parser_state_json: row.get(6)?,
                        updated_at_ms: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn put_checkpoint(&self, cp: &ScanCheckpoint) -> Result<()> {
        self.put_checkpoint_scoped(DEFAULT_SCOPE_KEY, cp)
    }

    pub fn put_checkpoint_scoped(&self, scope_key: &str, cp: &ScanCheckpoint) -> Result<()> {
        self.conn.execute(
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
            params![
                cp.key,
                cp.provider.as_str(),
                scope_key,
                cp.file_identity,
                cp.mtime_ms,
                cp.byte_offset as i64,
                cp.line_number as i64,
                cp.parser_state_json,
                cp.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    pub fn load_usage_events(
        &self,
        provider: Option<ProviderId>,
        since_ms: Option<i64>,
    ) -> Result<Vec<UsageEvent>> {
        self.load_usage_events_scoped(provider, None, since_ms)
    }

    pub fn load_usage_events_scoped(
        &self,
        provider: Option<ProviderId>,
        scope_key: Option<&str>,
        since_ms: Option<i64>,
    ) -> Result<Vec<UsageEvent>> {
        let mut sql = format!("{SELECT_USAGE_EVENTS} WHERE 1 = 1");
        let mut owned_params = Vec::new();
        if let Some(p) = provider {
            sql.push_str(" AND provider = ?");
            owned_params.push(Value::Text(p.as_str().to_string()));
        }
        if let Some(sk) = scope_key {
            sql.push_str(" AND scope_key = ?");
            owned_params.push(Value::Text(sk.to_string()));
        }
        if let Some(since) = since_ms {
            sql.push_str(" AND timestamp_ms >= ?");
            owned_params.push(Value::Integer(since));
        }
        sql.push_str(" ORDER BY timestamp_ms ASC, id ASC");

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(owned_params), read_usage_event)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Projection never exposes row ids, paths, line numbers or raw response timestamps.
    /// Keep the row layout shared with the detail reader, and stream older history
    /// from the same SQLite snapshot as the retained detail windows.
    pub(crate) fn projection_events(
        &self,
        provider: ProviderId,
        scope: Option<&str>,
        detail_from: i64,
        mut summarize: impl FnMut(&[UsageEvent]),
    ) -> Result<Vec<UsageEvent>> {
        let mut sql = String::from(
            "SELECT '', provider, source, session_id, session_title, timestamp_ms,
                    model, service_tier, uncached_input_tokens, cache_read_tokens,
                    cache_write_tokens, output_tokens, reasoning_tokens, duration_ms,
                    output_duration_ms, NULL, NULL, limit_ids_json, '', 0
             FROM usage_events WHERE provider = ?1",
        );
        if scope.is_some() {
            sql.push_str(" AND scope_key = ?2");
        }
        sql.push_str(" ORDER BY timestamp_ms, id");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = match scope {
            Some(key) => stmt.query(params![provider.as_str(), key])?,
            None => stmt.query([provider.as_str()])?,
        };
        let mut older = Vec::new();
        let mut recent = Vec::new();
        while let Some(row) = rows.next()? {
            let event = read_usage_event(row)?;
            if event.timestamp_ms >= detail_from {
                recent.push(event);
            } else {
                older.push(event);
                if older.len() == 512 {
                    summarize(&older);
                    older.clear();
                }
            }
        }
        if !older.is_empty() {
            summarize(&older);
        }
        Ok(recent)
    }

    /// Read only timing candidates from the affected sessions. The session/time
    /// index also serves the IN query without constructing a placeholder per id.
    pub(crate) fn codex_timing_events(
        &self,
        scope: &str,
        threads: Option<&BTreeSet<String>>,
        new_ids: &HashSet<&str>,
        replaced_paths: &HashSet<&str>,
        occupied: &mut HashSet<(String, i64)>,
    ) -> Result<Vec<UsageEvent>> {
        if threads.is_some_and(BTreeSet::is_empty) {
            return Ok(Vec::new());
        }
        let mut sql = format!(
            "{SELECT_USAGE_EVENTS}
            WHERE provider = 'codex' AND scope_key = ?1
            AND duration_ms > 0 AND response_end_ms IS NOT NULL"
        );
        let mut values = vec![scope.to_owned()];
        if let Some(threads) = threads {
            sql.push_str(" AND session_id IN (SELECT value FROM json_each(?2))");
            values.push(serde_json::to_string(threads)?);
        }
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next()? {
            if new_ids.contains(row.get_ref("id")?.as_str()?)
                || replaced_paths.contains(row.get_ref("source_path")?.as_str()?)
            {
                continue;
            }
            if let Some(ms) = row.get::<_, Option<i64>>("response_received_at_ms")? {
                occupied.insert((row.get("session_id")?, ms));
            } else {
                pending.push(read_usage_event(row)?);
            }
        }
        Ok(pending)
    }

    pub(crate) fn session_requests(
        &self,
        scope: ScanScope<'_>,
        session_id: &str,
        before: Option<&SessionRequestCursor>,
    ) -> Result<SessionRequestsPage> {
        let mut sql = format!(
            "{SELECT_USAGE_EVENTS} WHERE provider = ? AND scope_key = ? AND session_id = ?"
        );
        let mut parameters = vec![
            Value::Text(scope.provider.as_str().to_string()),
            Value::Text(scope.key.to_string()),
            Value::Text(session_id.to_string()),
        ];
        if let Some(cursor) = before {
            sql.push_str(" AND (timestamp_ms, id) < (?, ?)");
            parameters.push(Value::Integer(cursor.timestamp_ms));
            parameters.push(Value::Text(cursor.id.clone()));
        }
        sql.push_str(" ORDER BY timestamp_ms DESC, id DESC LIMIT ?");
        parameters.push(Value::Integer(SESSION_REQUEST_PAGE_SIZE as i64 + 1));
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut events = stmt
            .query_map(params_from_iter(parameters), read_usage_event)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = events.len() > SESSION_REQUEST_PAGE_SIZE;
        events.truncate(SESSION_REQUEST_PAGE_SIZE);
        let next_cursor = events
            .last()
            .filter(|_| has_more)
            .map(|event| format!("{}:{}", event.timestamp_ms, event.id));
        Ok(SessionRequestsPage {
            items: events.into_iter().map(Into::into).collect(),
            next_cursor,
        })
    }

    pub fn load_quota_snapshots(
        &self,
        provider: Option<ProviderId>,
        since_ms: Option<i64>,
    ) -> Result<Vec<QuotaSnapshot>> {
        self.load_quota_snapshots_scoped(provider, None, since_ms)
    }

    pub fn load_quota_snapshots_scoped(
        &self,
        provider: Option<ProviderId>,
        scope_key: Option<&str>,
        since_ms: Option<i64>,
    ) -> Result<Vec<QuotaSnapshot>> {
        let mut sql = format!("SELECT {QUOTA_SNAPSHOT_COLUMNS} FROM quota_snapshots WHERE 1 = 1");
        let mut owned_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(p) = provider {
            sql.push_str(" AND provider = ?");
            owned_params.push(rusqlite::types::Value::Text(p.as_str().to_string()));
        }
        if let Some(sk) = scope_key {
            sql.push_str(" AND scope_key = ?");
            owned_params.push(rusqlite::types::Value::Text(sk.to_string()));
        }
        if let Some(since) = since_ms {
            sql.push_str(" AND observed_at_ms >= ?");
            owned_params.push(rusqlite::types::Value::Integer(since));
        }
        sql.push_str(" ORDER BY observed_at_ms ASC, id ASC");

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(owned_params.iter()),
            quota_snapshot_from_row,
        )?;

        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub(crate) fn has_weekly_snapshots_before(
        &self,
        provider: ProviderId,
        scope_key: &str,
        before_ms: i64,
    ) -> Result<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT EXISTS (
                SELECT 1 FROM quota_snapshots
                WHERE provider = ?1 AND scope_key = ?2
                  AND window_kind = 'weekly' AND bucket_kind = 'account'
                  AND observed_at_ms < ?3
            )",
        )?;
        Ok(
            stmt.query_row(params![provider.as_str(), scope_key, before_ms], |r| {
                r.get(0)
            })?,
        )
    }

    pub fn load_weekly_cycles(
        &self,
        provider: ProviderId,
        bucket_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WeeklyCycleRecord>> {
        self.load_weekly_cycles_scoped(provider, None, bucket_id, limit)
    }

    pub fn load_weekly_cycles_scoped(
        &self,
        provider: ProviderId,
        scope_key: Option<&str>,
        bucket_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WeeklyCycleRecord>> {
        let mut sql = String::from(
            "
            SELECT provider, bucket_id, cycle_start_ms, cycle_end_ms,
                   max_used_percent, used_input_tokens, cache_hit_rate_pct,
                   used_cost_usd, inferred_full_week_usd, inferred_full_week_input_tokens,
                   updated_at_ms, window_mode, plan_tier,
                   used_total_tokens, inferred_full_week_total_tokens,
                   requests, used_uncached_input_tokens, used_cache_read_tokens,
                   used_cache_write_tokens, used_output_tokens, used_reasoning_tokens, models_json
            FROM weekly_cycle_archive
            WHERE provider = ?
            ",
        );
        let mut owned_params: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Text(provider.as_str().to_string())];
        if let Some(sk) = scope_key {
            sql.push_str(" AND scope_key = ?");
            owned_params.push(rusqlite::types::Value::Text(sk.to_string()));
        }
        if let Some(b) = bucket_id {
            sql.push_str(" AND bucket_id = ?");
            owned_params.push(rusqlite::types::Value::Text(b.to_string()));
        }
        sql.push_str(" ORDER BY cycle_start_ms DESC LIMIT ?");
        owned_params.push(rusqlite::types::Value::Integer(limit.max(1) as i64));

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(owned_params.iter()), |row| {
            let prov_str: String = row.get(0)?;
            let plan_raw: String = row.get(12)?;
            let plan_tier = if plan_raw.is_empty() {
                None
            } else {
                Some(plan_raw)
            };
            let models_raw: Option<String> = row.get(21)?;
            let models = models_raw
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            Ok(WeeklyCycleRecord {
                provider: ProviderId::from_db(&prov_str).unwrap_or(provider),
                bucket_id: row.get(1)?,
                cycle_start_ms: row.get(2)?,
                cycle_end_ms: row.get(3)?,
                max_used_percent: row.get(4)?,
                used_input_tokens: row.get::<_, i64>(5)?.max(0) as u64,
                used_total_tokens: row.get::<_, Option<i64>>(13)?.map(|v| v.max(0) as u64),
                requests: row.get::<_, Option<i64>>(15)?.map(|v| v.max(0) as u64),
                used_uncached_input_tokens: row.get::<_, Option<i64>>(16)?.map(|v| v.max(0) as u64),
                used_cache_read_tokens: row.get::<_, Option<i64>>(17)?.map(|v| v.max(0) as u64),
                used_cache_write_tokens: row.get::<_, Option<i64>>(18)?.map(|v| v.max(0) as u64),
                used_output_tokens: row.get::<_, Option<i64>>(19)?.map(|v| v.max(0) as u64),
                used_reasoning_tokens: row.get::<_, Option<i64>>(20)?.map(|v| v.max(0) as u64),
                cache_hit_rate_pct: row.get(6)?,
                used_cost_usd: row.get(7)?,
                inferred_full_week_usd: row.get(8)?,
                inferred_full_week_input_tokens: row
                    .get::<_, Option<i64>>(9)?
                    .map(|v| v.max(0) as u64),
                inferred_full_week_total_tokens: row
                    .get::<_, Option<i64>>(14)?
                    .map(|v| v.max(0) as u64),
                models,
                updated_at_ms: row.get(10)?,
                window_mode: row.get(11)?,
                plan_tier,
            })
        })?;

        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        out.reverse();
        Ok(out)
    }

    /// Prunes old raw usage events and high-frequency quota snapshots.
    /// `weekly_cycle_archive` is intentionally retained permanently for Anti-Nerf comparisons.
    pub(crate) fn load_alert_deliveries(&self, since_ms: i64) -> Result<HashMap<String, i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT dedup_key, delivered_at_ms FROM alert_deliveries WHERE delivered_at_ms >= ?1",
        )?;
        let rows = stmt.query_map([since_ms], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn record_alert_delivery(
        &mut self,
        key: &str,
        at_ms: i64,
        since_ms: i64,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO alert_deliveries (dedup_key, delivered_at_ms) VALUES (?1, ?2)
             ON CONFLICT(dedup_key) DO UPDATE SET
                 delivered_at_ms = MAX(alert_deliveries.delivered_at_ms, excluded.delivered_at_ms)",
            params![key, at_ms],
        )?;
        tx.execute(
            "DELETE FROM alert_deliveries WHERE delivered_at_ms < ?1",
            [since_ms],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Exposes raw SQLite connection only for tests (e.g., fault-injection rollback testing).
    pub fn execute_raw_for_test(&self, sql: &str) -> Result<()> {
        self.conn.execute_batch(sql)?;
        Ok(())
    }
}

fn quota_snapshot_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<QuotaSnapshot> {
    Ok(QuotaSnapshot {
        id: row.get(0)?,
        provider: ProviderId::from_db(row.get_ref(1)?.as_str()?).unwrap_or(ProviderId::Antigravity),
        bucket_id: row.get(2)?,
        bucket_label: row.get(3)?,
        bucket_kind: QuotaBucketKind::from_db(row.get_ref(4)?.as_str()?),
        source_kind: QuotaSourceKind::from_db(row.get_ref(5)?.as_str()?),
        is_account_primary: row.get::<_, i64>(6)? != 0,
        plan_tier: row.get(7)?,
        window_kind: WindowKind::from_db(row.get_ref(8)?.as_str()?),
        window_duration_mins: row.get(9)?,
        used_percent: row.get(10)?,
        reset_at_ms: row.get(11)?,
        disabled: row.get::<_, i64>(12)? != 0,
        observed_at_ms: row.get(13)?,
        source_path: row.get(14)?,
    })
}

fn read_usage_event(row: &Row<'_>) -> rusqlite::Result<UsageEvent> {
    let provider = row.get_ref(1)?.as_str()?;
    let service_tier = row.get_ref(7)?.as_str()?;
    let limit_ids_json = row.get_ref(17)?.as_str()?;
    Ok(UsageEvent {
        id: row.get(0)?,
        provider: ProviderId::from_db(provider).unwrap_or(ProviderId::Antigravity),
        source: row.get(2)?,
        session_id: row.get(3)?,
        session_title: row.get(4)?,
        timestamp_ms: row.get(5)?,
        model: row.get(6)?,
        service_tier: ServiceTier::parse_loose(service_tier),
        uncached_input_tokens: row.get::<_, i64>(8)?.max(0) as u64,
        cache_read_tokens: row.get::<_, i64>(9)?.max(0) as u64,
        cache_write_tokens: row.get::<_, i64>(10)?.max(0) as u64,
        output_tokens: row.get::<_, i64>(11)?.max(0) as u64,
        reasoning_tokens: row.get::<_, i64>(12)?.max(0) as u64,
        duration_ms: row.get(13)?,
        output_duration_ms: row.get(14)?,
        response_end_ms: row.get(15)?,
        response_received_at_ms: row.get(16)?,
        limit_ids: match limit_ids_json {
            "[]" => Vec::new(),
            r#"["codex"]"# => vec!["codex".to_owned()],
            _ => serde_json::from_str(limit_ids_json).unwrap_or_default(),
        },
        source_path: row.get(18)?,
        source_line: row.get::<_, i64>(19)?.max(0) as u64,
    })
}

fn upsert_usage_events_in_tx(
    tx: &rusqlite::Transaction<'_>,
    scope_key: &str,
    events: &[UsageEvent],
) -> Result<usize> {
    if events.is_empty() {
        return Ok(0);
    }
    let mut changed = 0usize;
    let mut stmt = tx.prepare(
        "
        INSERT INTO usage_events (
            id, provider, scope_key, source, session_id, session_title, timestamp_ms,
            model, service_tier, uncached_input_tokens, cache_read_tokens,
            cache_write_tokens, output_tokens, reasoning_tokens, duration_ms,
            output_duration_ms, response_end_ms, response_received_at_ms,
            limit_ids_json, source_path, source_line
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15,
            ?16, ?17, ?18,
            ?19, ?20, ?21
        )
        ON CONFLICT(id) DO UPDATE SET
            scope_key = excluded.scope_key,
            session_title = COALESCE(excluded.session_title, usage_events.session_title),
            timestamp_ms = excluded.timestamp_ms,
            model = CASE WHEN excluded.model != 'unknown' THEN excluded.model ELSE usage_events.model END,
            service_tier = CASE WHEN excluded.service_tier != 'unknown' THEN excluded.service_tier ELSE usage_events.service_tier END,
            uncached_input_tokens = excluded.uncached_input_tokens,
            cache_read_tokens = excluded.cache_read_tokens,
            cache_write_tokens = excluded.cache_write_tokens,
            output_tokens = excluded.output_tokens,
            reasoning_tokens = excluded.reasoning_tokens,
            duration_ms = COALESCE(excluded.duration_ms, usage_events.duration_ms),
            output_duration_ms = COALESCE(excluded.output_duration_ms, usage_events.output_duration_ms),
            response_end_ms = COALESCE(excluded.response_end_ms, usage_events.response_end_ms),
            response_received_at_ms = COALESCE(excluded.response_received_at_ms, usage_events.response_received_at_ms),
            limit_ids_json = CASE WHEN excluded.limit_ids_json != '[]' THEN excluded.limit_ids_json ELSE usage_events.limit_ids_json END,
            source_path = excluded.source_path,
            source_line = excluded.source_line
        WHERE usage_events.scope_key IS NOT excluded.scope_key
           OR (excluded.session_title IS NOT NULL AND usage_events.session_title IS NOT excluded.session_title)
           OR (excluded.model != 'unknown' AND usage_events.model IS NOT excluded.model)
           OR (excluded.service_tier != 'unknown' AND usage_events.service_tier IS NOT excluded.service_tier)
           OR (excluded.limit_ids_json != '[]' AND usage_events.limit_ids_json IS NOT excluded.limit_ids_json)
           OR (excluded.duration_ms IS NOT NULL AND usage_events.duration_ms IS NOT excluded.duration_ms)
           OR (excluded.output_duration_ms IS NOT NULL AND usage_events.output_duration_ms IS NOT excluded.output_duration_ms)
           OR (excluded.response_end_ms IS NOT NULL AND usage_events.response_end_ms IS NOT excluded.response_end_ms)
           OR (excluded.response_received_at_ms IS NOT NULL AND usage_events.response_received_at_ms IS NOT excluded.response_received_at_ms)
           OR (usage_events.timestamp_ms, usage_events.uncached_input_tokens, usage_events.cache_read_tokens,
               usage_events.cache_write_tokens, usage_events.output_tokens, usage_events.reasoning_tokens,
               usage_events.source_path, usage_events.source_line)
              IS NOT
              (excluded.timestamp_ms, excluded.uncached_input_tokens, excluded.cache_read_tokens,
               excluded.cache_write_tokens, excluded.output_tokens, excluded.reasoning_tokens,
               excluded.source_path, excluded.source_line)
        ",
    )?;

    for ev in events {
        let limit_ids_json = serde_json::to_string(&ev.limit_ids)?;
        changed += stmt.execute(params![
            ev.id,
            ev.provider.as_str(),
            scope_key,
            ev.source,
            ev.session_id,
            ev.session_title,
            ev.timestamp_ms,
            ev.model,
            ev.service_tier.as_str(),
            ev.uncached_input_tokens as i64,
            ev.cache_read_tokens as i64,
            ev.cache_write_tokens as i64,
            ev.output_tokens as i64,
            ev.reasoning_tokens as i64,
            ev.duration_ms,
            ev.output_duration_ms,
            ev.response_end_ms,
            ev.response_received_at_ms,
            limit_ids_json,
            ev.source_path,
            ev.source_line as i64,
        ])?;
    }
    Ok(changed)
}

fn upsert_quota_snapshots_in_tx(
    tx: &rusqlite::Transaction<'_>,
    scope_key: &str,
    snapshots: &[QuotaSnapshot],
) -> Result<usize> {
    if snapshots.is_empty() {
        return Ok(0);
    }
    let mut changed = 0usize;
    let mut stmt = tx.prepare(
        "
        INSERT INTO quota_snapshots (
            id, provider, scope_key, bucket_id, bucket_label, bucket_kind, source_kind,
            is_account_primary, plan_tier, window_kind, window_duration_mins,
            used_percent, reset_at_ms, disabled, observed_at_ms, source_path
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16
        )
        ON CONFLICT(id) DO UPDATE SET
            scope_key = excluded.scope_key,
            source_path = COALESCE(excluded.source_path, quota_snapshots.source_path)
        WHERE quota_snapshots.scope_key IS NOT excluded.scope_key
           OR (excluded.source_path IS NOT NULL AND quota_snapshots.source_path IS NOT excluded.source_path)
        ",
    )?;
    for snap in snapshots {
        changed += stmt.execute(params![
            snap.id,
            snap.provider.as_str(),
            scope_key,
            snap.bucket_id,
            snap.bucket_label,
            snap.bucket_kind.as_str(),
            snap.source_kind.as_str(),
            if snap.is_account_primary { 1i64 } else { 0i64 },
            snap.plan_tier,
            snap.window_kind.as_str(),
            snap.window_duration_mins,
            snap.used_percent,
            snap.reset_at_ms,
            if snap.disabled { 1i64 } else { 0i64 },
            snap.observed_at_ms,
            snap.source_path,
        ])?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_or_less_complete_upsert_does_not_invalidate_statistics() {
        let mut ledger = Ledger::open_in_memory().unwrap();
        let mut event = sample_usage_event();
        event.response_received_at_ms = Some(11);
        let save = |db: &mut Ledger, e: &UsageEvent| {
            db.upsert_usage_events(std::slice::from_ref(e)).unwrap()
        };
        assert_eq!(save(&mut ledger, &event), 1);
        assert_eq!(save(&mut ledger, &event), 0);
        event.response_received_at_ms = None;
        event.model = "unknown".into();
        assert_eq!(save(&mut ledger, &event), 0);
        event.response_received_at_ms = Some(12);
        assert_eq!(save(&mut ledger, &event), 1);
    }

    fn sample_usage_event() -> UsageEvent {
        UsageEvent {
            id: "ev-1".into(),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "sess-1".into(),
            session_title: None,
            timestamp_ms: 1_790_000_000_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 10_000,
            cache_read_tokens: 90_000,
            cache_write_tokens: 0,
            output_tokens: 2_000,
            reasoning_tokens: 500,
            duration_ms: Some(20_000.0),
            output_duration_ms: Some(15_000.0),
            response_end_ms: Some(1_790_000_000_000),
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "rollout-a.jsonl".into(),
            source_line: 12,
        }
    }

    #[test]
    fn chronological_prices_cross_launch_and_fast_tier_boundaries() {
        let catalog = crate::pricing::PricingCatalog::builtin_only();
        for (model, tier, boundary) in [
            ("gpt-6.2-sol", ServiceTier::Standard, "2026-11-17T00:00:00Z"),
            ("gpt-5.6-sol", ServiceTier::Fast, "2026-07-30T00:00:00Z"),
        ] {
            let at = chrono::DateTime::parse_from_rfc3339(boundary)
                .unwrap()
                .timestamp_millis();
            let events = [at - 1, at, at + 1].map(|timestamp_ms| UsageEvent {
                model: model.to_owned(),
                service_tier: tier,
                timestamp_ms,
                ..sample_usage_event()
            });
            let prices = catalog.calculate_sorted(&events);
            assert!(!prices[0].is_priced && prices[1].is_priced);
            for (event, price) in events.iter().zip(prices.iter()) {
                assert_eq!(price.total_usd, catalog.calculate_event(event).total_usd);
            }
            assert!(std::sync::Arc::ptr_eq(
                prices[1].resolved.as_ref().unwrap(),
                prices[2].resolved.as_ref().unwrap(),
            ));
        }
    }

    #[test]
    fn codex_backfill_filters_sessions_and_respects_response_ownership() {
        let mut ledger = Ledger::open_in_memory().unwrap();
        let pending = sample_usage_event();
        let mut filled = pending.clone();
        filled.id = "filled".into();
        filled.response_received_at_ms = Some(filled.timestamp_ms - 100);
        let mut unrelated = pending.clone();
        unrelated.id = "other".into();
        unrelated.session_id = "other".into();
        ledger
            .upsert_usage_events_scoped("scope", &[pending, filled, unrelated])
            .unwrap();
        let threads = BTreeSet::from(["sess-1".to_owned()]);
        let mut occupied = HashSet::new();
        let rows = ledger
            .codex_timing_events(
                "scope",
                Some(&threads),
                &HashSet::new(),
                &HashSet::new(),
                &mut occupied,
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "ev-1");
        assert!(occupied.contains(&("sess-1".into(), rows[0].timestamp_ms - 100)));
        occupied.clear();
        let rows = ledger
            .codex_timing_events(
                "scope",
                Some(&threads),
                &HashSet::new(),
                &HashSet::from(["rollout-a.jsonl"]),
                &mut occupied,
            )
            .unwrap();
        assert!(rows.is_empty() && occupied.is_empty());
    }

    #[test]
    fn session_request_pages_are_scoped_and_stable_across_inserts() {
        let mut ledger = Ledger::open_in_memory().unwrap();
        let reference = sample_usage_event();
        let scope = ScanScope {
            provider: reference.provider,
            key: "active",
        };
        let events: Vec<_> = (0..SESSION_REQUEST_PAGE_SIZE + 3)
            .map(|index| UsageEvent {
                id: format!("event:{index:02}"),
                cache_write_tokens: 2_500,
                duration_ms: (index != 0).then_some(20_000.0),
                output_duration_ms: (index != 0).then_some(15_000.0),
                ..reference.clone()
            })
            .collect();
        ledger
            .upsert_usage_events_scoped(scope.key, &events)
            .unwrap();
        ledger
            .upsert_usage_events_scoped(
                "other",
                &[UsageEvent {
                    id: "other-scope".into(),
                    ..reference.clone()
                }],
            )
            .unwrap();
        ledger
            .upsert_usage_events_scoped(
                scope.key,
                &[
                    UsageEvent {
                        id: "other-session".into(),
                        session_id: "another-session".into(),
                        ..reference.clone()
                    },
                    UsageEvent {
                        id: "other-provider".into(),
                        provider: ProviderId::Antigravity,
                        ..reference.clone()
                    },
                ],
            )
            .unwrap();

        let first = ledger.session_requests(scope, "sess-1", None).unwrap();
        assert_eq!(first.items.len(), SESSION_REQUEST_PAGE_SIZE);
        assert_eq!(first.items[0].id, "event:52");
        assert_eq!(first.items[0].total_input_tokens, 102_500);
        assert_eq!(first.items[0].cache_hit_rate_pct, 90.0);
        assert_eq!(first.items[0].duration_ms, Some(20_000.0));
        assert_eq!(first.items[0].tps, Some(100.0));
        let cursor = SessionRequestCursor::try_from(first.next_cursor.unwrap()).unwrap();
        assert_eq!(cursor.id, "event:03");
        ledger
            .upsert_usage_events_scoped(
                scope.key,
                &[UsageEvent {
                    id: "newest".into(),
                    timestamp_ms: reference.timestamp_ms + 1,
                    ..reference
                }],
            )
            .unwrap();

        let next = ledger
            .session_requests(scope, "sess-1", Some(&cursor))
            .unwrap();
        let ids: Vec<_> = next.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["event:02", "event:01", "event:00"]);
        assert_eq!(next.items[2].duration_ms, None);
        assert_eq!(next.items[2].tps, None);
        assert!(next.next_cursor.is_none());
    }

    #[test]
    fn roundtrips_events_snapshots_and_weekly_archive() {
        let mut ledger = Ledger::open_in_memory().unwrap();
        ledger.upsert_usage_events(&[sample_usage_event()]).unwrap();
        let loaded = ledger
            .load_usage_events(Some(ProviderId::Codex), None)
            .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].total_input_tokens(), 100_000);
        assert_eq!(loaded[0].non_reasoning_output_tokens(), 1_500);

        let cycle = WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: 1_789_000_000_000,
            cycle_end_ms: 1_789_604_800_000,
            max_used_percent: 42.0,
            used_input_tokens: 42_000_000,
            used_total_tokens: Some(43_000_000),
            requests: Some(120),
            used_uncached_input_tokens: Some(4_200_000),
            used_cache_read_tokens: Some(37_800_000),
            used_cache_write_tokens: Some(0),
            used_output_tokens: Some(1_000_000),
            used_reasoning_tokens: Some(250_000),
            cache_hit_rate_pct: 90.0,
            used_cost_usd: 84.0,
            inferred_full_week_usd: Some(200.0),
            inferred_full_week_input_tokens: Some(100_000_000),
            inferred_full_week_total_tokens: Some(102_380_952),
            models: Vec::new(),
            updated_at_ms: 1_790_000_000_000,
            window_mode: "fixed".into(),
            plan_tier: Some("plus".into()),
        };
        ledger.upsert_weekly_cycle(&cycle).unwrap();
        let cycles = ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap();
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].inferred_full_week_usd, Some(200.0));
    }
}
