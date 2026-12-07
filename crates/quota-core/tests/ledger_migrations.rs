use chrono::Utc;
use quota_core::aggregator::build_dashboard;
use quota_core::config::AppConfig;
use quota_core::forecast::WEEKLY_MS;
use quota_core::ledger::Ledger;
use quota_core::model::{ProviderId, QuotaBucketKind, QuotaSnapshot, QuotaSourceKind, WindowKind};
use quota_core::pricing::PricingCatalog;
use quota_core::providers::codex::CodexProvider;
use quota_core::providers::sha256_hex;
use quota_core::providers::QuotaProvider;
use quota_core::watcher::QuotaEngine;
use rusqlite::Connection;
use std::collections::HashMap;
use std::fs::{self, File};
use std::time::{Duration as StdDuration, SystemTime};
use tempfile::tempdir;

mod common;
use common::ts;

#[test]
fn codex_home_isolation_prevents_cross_directory_contamination() {
    let dir = tempdir().unwrap();
    let ledger_path = dir.path().join("shared-ledger.sqlite");
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let event_iso = (now - chrono::Duration::minutes(2)).to_rfc3339();
    let reset_5h = (now + chrono::Duration::hours(4)).timestamp();
    let reset_wk = (now + chrono::Duration::days(5)).timestamp();

    let make_home = |name: &str, input_tokens: u64, used_pct: i64| {
        let home = dir.path().join(name);
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let rollout = sessions.join(format!(
            "rollout-2026-11-29-11111111-2222-3333-4444-{name:0>12}.jsonl"
        ));
        let line1 = format!(
            r#"{{"timestamp":"{event_iso}","type":"turn_context","payload":{{"turn_id":"t1","model":"gpt-6.2-sol"}}}}"#
        );
        let line2 = format!(
            r#"{{"timestamp":"{event_iso}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{input_tokens},"cached_input_tokens":0,"output_tokens":1000}},"total_token_usage":{{"input_tokens":{input_tokens},"cached_input_tokens":0,"output_tokens":1000}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","primary":{{"used_percent":{used_pct},"window_minutes":300,"resets_at":{reset_5h}}},"secondary":{{"used_percent":{used_pct},"window_minutes":10080,"resets_at":{reset_wk}}}}}}}}}"#
        );
        fs::write(&rollout, format!("{line1}\n{line2}\n")).unwrap();
        home
    };

    let home_a = make_home("homea", 200_000, 72);
    let home_b = make_home("homeb", 400_000, 10);

    // Scan home A into shared ledger
    let mut cfg_a = AppConfig::default();
    cfg_a.antigravity.enabled = false;
    cfg_a.codex.codex_home = Some(home_a);
    let mut engine_a = QuotaEngine::new(
        cfg_a,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&ledger_path).unwrap(),
    )
    .unwrap();
    let (_, vm_a, _, _) = engine_a.refresh_once_at(true, now_ms).unwrap();
    let cdx_a = &vm_a.providers[1];
    assert_eq!(cdx_a.windows.this_week.total_input_tokens, 200_000);
    assert_eq!(
        cdx_a.five_hour_quota.as_ref().unwrap().used_percent,
        Some(72.0)
    );

    // Switch --codex-home to home B sharing the EXACT SAME ledger file -> ZERO cross-contamination!
    let mut cfg_b = AppConfig::default();
    cfg_b.antigravity.enabled = false;
    cfg_b.codex.codex_home = Some(home_b);
    let mut engine_b = QuotaEngine::new(
        cfg_b,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&ledger_path).unwrap(),
    )
    .unwrap();
    let (_, vm_b, _, _) = engine_b.refresh_once_at(true, now_ms + 1_000).unwrap();
    let cdx_b = &vm_b.providers[1];
    assert_eq!(
        cdx_b.windows.this_week.total_input_tokens, 400_000,
        "home B must show 400k, never 600k mixed with home A"
    );
    assert_eq!(
        cdx_b.five_hour_quota.as_ref().unwrap().used_percent,
        Some(10.0),
        "home B quota must be 10%, never home A's 72%"
    );
}

#[test]
fn legacy_ledger_upgrade_preserves_cleaned_history_and_scrubs_prompt_titles() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy-ledger.sqlite");
    let now_ms = Utc::now().timestamp_millis();

    // Create a genuine PRE-SCOPING ledger schema (no `scope_key` column, no `quota_snapshots.source_path`)
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE usage_events (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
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
            CREATE TABLE quota_snapshots (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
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
                observed_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE weekly_cycle_archive (
                provider TEXT NOT NULL,
                bucket_id TEXT NOT NULL,
                cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL,
                max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL,
                cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL,
                inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (provider, bucket_id, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                file_identity TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL,
                byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL,
                parser_state_json TEXT,
                updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();

        // Insert 500k historical Codex usage belonging to `home_a` (file already deleted)
        // PLUS a 1,000-token live file inside `home_a` that STILL exists on disk!
        let home_a = dir.path().join("codex-a");
        fs::create_dir_all(home_a.join("sessions")).unwrap();
        let deleted_a_path = home_a
            .join("sessions")
            .join("rollout-2026-11-20-11111111-2222-3333-4444-aaaaaaaaaaaa.jsonl");
        let live_a_path = home_a
            .join("sessions")
            .join("rollout-2026-11-29-11111111-2222-3333-4444-bbbbbbbbbbbb.jsonl");
        let now_iso = Utc::now().to_rfc3339();
        let live_a_content = format!(
            "{}\n",
            format_args!(
                r#"{{"timestamp":"{now_iso}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":0,"output_tokens":50}},"total_token_usage":{{"input_tokens":1000,"cached_input_tokens":0,"output_tokens":50}}}}}}}}"#
            )
        );
        fs::write(&live_a_path, &live_a_content).unwrap();

        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:old-del','codex','rollout','s-old',NULL,?1,'gpt-6.2-sol','standard',500000,0,0,5000,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 3_600_000, deleted_a_path.to_string_lossy().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:old-live','codex','rollout','s-live',NULL,?1,'gpt-6.2-sol','standard',1000,0,0,50,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 60_000, live_a_path.to_string_lossy().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO quota_snapshots VALUES ('cdx:old-q','codex','codex',NULL,'account','rollout',1,'plus','five_hour',300,72.0,?1,0,?2)",
            rusqlite::params![now_ms + 3 * 3_600_000, now_ms - 60_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO weekly_cycle_archive VALUES ('codex','codex',?1,?2,40.0,500000,50.0,10.0,25.0,1250000,?3)",
            rusqlite::params![now_ms - 14 * 86_400_000, now_ms - 7 * 86_400_000, now_ms - 7 * 86_400_000],
        )
        .unwrap();

        // Insert legacy Antigravity prompt title in usage_events, top-level checkpoint `title`,
        // AND nested `pending_timing.event.sessionTitle`!
        conn.execute(
            "INSERT INTO usage_events VALUES ('agy:old1','antigravity','cli','c-old','secret prompt on disk',?1,'gemini-4-neon','standard',10000,0,0,500,0,NULL,NULL,NULL,NULL,'[]','C:/deleted/transcript.jsonl',1)",
            rusqlite::params![now_ms - 3_600_000],
        )
        .unwrap();
        let nested_cp = r#"{"title":"secret prompt on disk","pending_timing":{"step_index":1,"event":{"id":"agy:old1","provider":"antigravity","source":"cli","sessionId":"c-old","sessionTitle":"nested secret prompt","timestampMs":1795000000000,"model":"gemini-4-neon","serviceTier":"standard","uncachedInputTokens":10000,"cacheReadTokens":0,"cacheWriteTokens":0,"outputTokens":500,"reasoningTokens":0,"limitIds":[],"sourcePath":"t.jsonl","sourceLine":1}}}"#;
        conn.execute(
            "INSERT INTO scan_checkpoints VALUES ('agy:old-cp','antigravity','id1',1,100,2,?1,?2)",
            rusqlite::params![nested_cp, now_ms - 3_600_000],
        )
        .unwrap();
    }

    // P1-2: Open DIFFERENT directory `home_b` FIRST (400k + 10%) -> MUST NOT steal `home_a`'s 500k / 72%!
    let home_b = dir.path().join("codex-b");
    fs::create_dir_all(home_b.join("sessions")).unwrap();
    let now = Utc::now();
    let ev_iso_b = (now - chrono::Duration::seconds(30)).to_rfc3339();
    let reset_5h = (now + chrono::Duration::hours(4)).timestamp();
    let rollout_b = home_b
        .join("sessions")
        .join("rollout-2026-11-29-11111111-2222-3333-4444-cccccccccccc.jsonl");
    let content_b = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{ev_iso_b}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":400000,"cached_input_tokens":0,"output_tokens":500}},"total_token_usage":{{"input_tokens":400000,"cached_input_tokens":0,"output_tokens":500}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","primary":{{"used_percent":10,"window_minutes":300,"resets_at":{reset_5h}}}}}}}}}"#
        )
    );
    fs::write(&rollout_b, content_b).unwrap();

    let mut cfg_b = AppConfig::default();
    cfg_b.antigravity.enabled = false;
    cfg_b.codex.codex_home = Some(home_b);
    let mut engine_b = QuotaEngine::new(
        cfg_b,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_path).unwrap(),
    )
    .unwrap();
    let (_, vm_b, _, _) = engine_b.refresh_once_at(true, now_ms).unwrap();
    assert_eq!(
        vm_b.providers[1].windows.all_time.total_input_tokens, 400_000,
        "opening home B first must NOT claim home A's deleted 500k legacy history"
    );
    assert_eq!(
        vm_b.providers[1]
            .five_hour_quota
            .as_ref()
            .unwrap()
            .used_percent,
        Some(10.0),
        "opening home B first must NOT claim home A's 72% legacy quota"
    );

    // Now open `home_a` -> adopts its 500k deleted + rescans its 1,000 live ONCE (= 501,000, NOT 0 and NOT 502,000!)
    // AND recovers its 72% quota + weekly archive!
    let home_a = dir.path().join("codex-a");
    let mut cfg_a = AppConfig::default();
    cfg_a.antigravity.enabled = false;
    cfg_a.codex.codex_home = Some(home_a);
    let mut engine_a = QuotaEngine::new(
        cfg_a,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_path).unwrap(),
    )
    .unwrap();
    let (_, vm_a, _, _) = engine_a.refresh_once_at(true, now_ms + 1_000).unwrap();
    assert_eq!(
        vm_a.providers[1].windows.all_time.total_input_tokens, 501_000,
        "home A must keep 500k deleted + 1,000 live with zero double counting"
    );
    assert_eq!(
        vm_a.providers[1]
            .five_hour_quota
            .as_ref()
            .unwrap()
            .used_percent,
        Some(72.0)
    );
    assert_eq!(vm_a.providers[1].anti_nerf.history_weeks.len(), 1);

    // P1-3: Verify BOTH top-level title AND nested pending_timing.event.sessionTitle were scrubbed on disk!
    let verify_conn = Connection::open(&db_path).unwrap();
    let agy_title: Option<String> = verify_conn
        .query_row(
            "SELECT session_title FROM usage_events WHERE id = 'agy:old1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        agy_title, None,
        "legacy Antigravity session_title must be scrubbed on open"
    );
    let cp_json: Option<String> = verify_conn
        .query_row(
            "SELECT parser_state_json FROM scan_checkpoints WHERE key = 'agy:old-cp'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let cp_str = cp_json.as_deref().unwrap_or("");
    assert!(
        !cp_str.contains("secret prompt") && !cp_str.contains("nested secret"),
        "legacy Antigravity checkpoint top-level title AND nested pending_timing.event.sessionTitle must be scrubbed"
    );
}

#[test]
fn legacy_mixed_ab_ledger_quarantines_ambiguous_quotas_regardless_of_open_order() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("mixed-legacy.sqlite");
    let home_a = dir.path().join("home-a");
    let home_b = dir.path().join("home-b");
    fs::create_dir_all(home_a.join("sessions")).unwrap();
    fs::create_dir_all(home_b.join("sessions")).unwrap();

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let ev_iso_b = (now - chrono::Duration::seconds(30)).to_rfc3339();
    let reset_5h = (now + chrono::Duration::hours(4)).timestamp();

    let path_a_del = home_a
        .join("sessions")
        .join("rollout-2026-11-29-11111111-2222-3333-4444-aaaaaaaaaaaa.jsonl");
    let path_b_live = home_b
        .join("sessions")
        .join("rollout-2026-11-29-11111111-2222-3333-4444-bbbbbbbbbbbb.jsonl");
    let content_b = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{ev_iso_b}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":400000,"cached_input_tokens":0,"output_tokens":500}},"total_token_usage":{{"input_tokens":400000,"cached_input_tokens":0,"output_tokens":500}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","primary":{{"used_percent":10,"window_minutes":300,"resets_at":{reset_5h}}}}}}}}}"#
        )
    );
    fs::write(&path_b_live, &content_b).unwrap();

    // Create a genuine mixed pre-scoping ledger containing BOTH A and B events + A's 72% quota + weekly archive
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE usage_events (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, source TEXT NOT NULL,
                session_id TEXT NOT NULL, session_title TEXT, timestamp_ms INTEGER NOT NULL,
                model TEXT NOT NULL, service_tier TEXT NOT NULL,
                uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
                cache_write_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL, duration_ms REAL, output_duration_ms REAL,
                response_end_ms INTEGER, response_received_at_ms INTEGER,
                limit_ids_json TEXT NOT NULL, source_path TEXT NOT NULL, source_line INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE quota_snapshots (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, bucket_id TEXT NOT NULL,
                bucket_label TEXT, bucket_kind TEXT NOT NULL, source_kind TEXT NOT NULL,
                is_account_primary INTEGER NOT NULL, plan_tier TEXT, window_kind TEXT NOT NULL,
                window_duration_mins INTEGER, used_percent REAL, reset_at_ms INTEGER,
                disabled INTEGER NOT NULL DEFAULT 0, observed_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE weekly_cycle_archive (
                provider TEXT NOT NULL, bucket_id TEXT NOT NULL, cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL, max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL, cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL, inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER, updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (provider, bucket_id, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY, provider TEXT NOT NULL, file_identity TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL, byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL, parser_state_json TEXT, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:a1','codex','rollout','sa',NULL,?1,'gpt-6.2-sol','standard',200000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 120_000, path_a_del.to_string_lossy().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:b1','codex','rollout','sb',NULL,?1,'gpt-6.2-sol','standard',400000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 30_000, path_b_live.to_string_lossy().to_string()],
        )
        .unwrap();
        // A's newer 72% snapshot stored unattributed in legacy quota_snapshots
        conn.execute(
            "INSERT INTO quota_snapshots VALUES ('cdx:qa','codex','codex',NULL,'account','rollout',1,'plus','five_hour',300,72.0,?1,0,?2)",
            rusqlite::params![reset_5h * 1_000, now_ms - 5_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO weekly_cycle_archive VALUES ('codex','codex',?1,?2,40.0,200000,50.0,10.0,25.0,500000,?3)",
            rusqlite::params![now_ms - 14 * 86_400_000, now_ms - 7 * 86_400_000, now_ms - 7 * 86_400_000],
        )
        .unwrap();
    }

    // Open A FIRST -> claims A's 200k event AND quarantines ambiguous mixed quotas/archives!
    let mut cfg_a = AppConfig::default();
    cfg_a.antigravity.enabled = false;
    cfg_a.codex.codex_home = Some(home_a.clone());
    let mut eng_a = QuotaEngine::new(
        cfg_a,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_path).unwrap(),
    )
    .unwrap();
    let (_, vm_a, _, _) = eng_a.refresh_once_at(true, now_ms).unwrap();
    assert_eq!(
        vm_a.providers[1].windows.all_time.total_input_tokens,
        200_000
    );
    assert!(vm_a.providers[1].five_hour_quota.is_none());

    // Open B SECOND -> MUST show ONLY B's 400k and B's 10%, NEVER stealing A's 72% or archive!
    let mut cfg_b = AppConfig::default();
    cfg_b.antigravity.enabled = false;
    cfg_b.codex.codex_home = Some(home_b);
    let mut eng_b = QuotaEngine::new(
        cfg_b,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_path).unwrap(),
    )
    .unwrap();
    let (_, vm_b, _, _) = eng_b.refresh_once_at(true, now_ms + 1_000).unwrap();
    assert_eq!(
        vm_b.providers[1].windows.all_time.total_input_tokens,
        400_000
    );
    assert_eq!(
        vm_b.providers[1]
            .five_hour_quota
            .as_ref()
            .unwrap()
            .used_percent,
        Some(10.0),
        "B opened after A must NOT steal A's 72% legacy quota from mixed ledger"
    );
    assert!(
        vm_b.providers[1].anti_nerf.history_weeks.is_empty(),
        "B must NOT steal ambiguous legacy weekly archive from mixed ledger"
    );
}

#[test]
fn legacy_upgrade_deduplicates_rollout_moved_to_archived_sessions() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("moved-legacy.sqlite");
    let home = dir.path().join("codex-home");
    fs::create_dir_all(home.join("sessions")).unwrap();
    fs::create_dir_all(home.join("archived_sessions")).unwrap();

    let fname = "rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl";
    let old_sessions_path = home.join("sessions").join(fname);
    let moved_archived_path = home.join("archived_sessions").join(fname);
    let ts_str = "2026-11-29T10:00:00Z";
    let ts_ms = ts(ts_str);
    let content = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{ts_str}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":123000,"cached_input_tokens":0,"output_tokens":500,"total_tokens":123500}},"total_token_usage":{{"input_tokens":123000,"cached_input_tokens":0,"output_tokens":500,"total_tokens":123500}}}}}}}}"#
        )
    );
    // File now ONLY exists in archived_sessions/ (already moved out of sessions/ before upgrade!)
    fs::write(&moved_archived_path, &content).unwrap();

    // Legacy ID produced before scoping: `cdx:<sha256(basename:ts_ms:...)>`
    let legacy_hash = sha256_hex(&format!(
        "{}:{ts_ms}:123000:0:0:500:0:123500",
        fname.to_ascii_lowercase()
    ));
    let legacy_id = format!("cdx:{legacy_hash}");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE usage_events (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, source TEXT NOT NULL,
                session_id TEXT NOT NULL, session_title TEXT, timestamp_ms INTEGER NOT NULL,
                model TEXT NOT NULL, service_tier TEXT NOT NULL,
                uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
                cache_write_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL, duration_ms REAL, output_duration_ms REAL,
                response_end_ms INTEGER, response_received_at_ms INTEGER,
                limit_ids_json TEXT NOT NULL, source_path TEXT NOT NULL, source_line INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE quota_snapshots (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, bucket_id TEXT NOT NULL,
                bucket_label TEXT, bucket_kind TEXT NOT NULL, source_kind TEXT NOT NULL,
                is_account_primary INTEGER NOT NULL, plan_tier TEXT, window_kind TEXT NOT NULL,
                window_duration_mins INTEGER, used_percent REAL, reset_at_ms INTEGER,
                disabled INTEGER NOT NULL DEFAULT 0, observed_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE weekly_cycle_archive (
                provider TEXT NOT NULL, bucket_id TEXT NOT NULL, cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL, max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL, cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL, inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER, updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (provider, bucket_id, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY, provider TEXT NOT NULL, file_identity TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL, byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL, parser_state_json TEXT, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES (?1,'codex','rollout','11111111-2222-3333-4444-555555555555',NULL,?2,'gpt-6.2-sol','standard',123000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?3,1)",
            rusqlite::params![legacy_id, ts_ms, old_sessions_path.to_string_lossy().to_string()],
        )
        .unwrap();
    }

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.codex_home = Some(home);
    let mut engine = QuotaEngine::new(
        cfg,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_path).unwrap(),
    )
    .unwrap();
    let (_, vm, _, _) = engine.refresh_once_at(true, ts_ms + 60_000).unwrap();
    assert_eq!(
        vm.providers[1].windows.all_time.total_input_tokens, 123_000,
        "rollout moved from sessions/ to archived_sessions/ before upgrade must deduplicate to 123k, not 246k"
    );
    assert_eq!(vm.providers[1].windows.all_time.requests, 1);
}

#[test]
fn legacy_mixed_ledger_with_relative_path_event_is_order_independent() {
    let dir = tempdir().unwrap();
    let home_a = dir.path().join("home-a");
    let home_b = dir.path().join("home-b");
    fs::create_dir_all(home_a.join("sessions")).unwrap();
    fs::create_dir_all(home_b.join("sessions")).unwrap();

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let ev_iso_b = (now - chrono::Duration::seconds(30)).to_rfc3339();
    let path_a_del = home_a
        .join("sessions")
        .join("rollout-2026-11-29-11111111-2222-3333-4444-aaaaaaaaaaaa.jsonl");
    let path_b_live = home_b
        .join("sessions")
        .join("rollout-2026-11-29-11111111-2222-3333-4444-bbbbbbbbbbbb.jsonl");
    let content_b = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{ev_iso_b}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":400000,"cached_input_tokens":0,"output_tokens":500}},"total_token_usage":{{"input_tokens":400000,"cached_input_tokens":0,"output_tokens":500}}}}}}}}"#
        )
    );
    fs::write(&path_b_live, &content_b).unwrap();

    let seed_mixed_db = |db_path: &std::path::Path| {
        let conn = Connection::open(db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE usage_events (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, source TEXT NOT NULL,
                session_id TEXT NOT NULL, session_title TEXT, timestamp_ms INTEGER NOT NULL,
                model TEXT NOT NULL, service_tier TEXT NOT NULL,
                uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
                cache_write_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL, duration_ms REAL, output_duration_ms REAL,
                response_end_ms INTEGER, response_received_at_ms INTEGER,
                limit_ids_json TEXT NOT NULL, source_path TEXT NOT NULL, source_line INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE quota_snapshots (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, bucket_id TEXT NOT NULL,
                bucket_label TEXT, bucket_kind TEXT NOT NULL, source_kind TEXT NOT NULL,
                is_account_primary INTEGER NOT NULL, plan_tier TEXT, window_kind TEXT NOT NULL,
                window_duration_mins INTEGER, used_percent REAL, reset_at_ms INTEGER,
                disabled INTEGER NOT NULL DEFAULT 0, observed_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE weekly_cycle_archive (
                provider TEXT NOT NULL, bucket_id TEXT NOT NULL, cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL, max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL, cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL, inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER, updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (provider, bucket_id, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY, provider TEXT NOT NULL, file_identity TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL, byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL, parser_state_json TEXT, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
        // Rooted A deleted event (200k), rooted B live event (400k), PLUS relative-path event (75k)!
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:a-del','codex','rollout','sa',NULL,?1,'gpt-6.2-sol','standard',200000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 120_000, path_a_del.to_string_lossy().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:b-live','codex','rollout','sb',NULL,?1,'gpt-6.2-sol','standard',400000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 30_000, path_b_live.to_string_lossy().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:rel-75k','codex','rollout','srel',NULL,?1,'gpt-6.2-sol','standard',75000,0,0,100,0,NULL,NULL,NULL,NULL,'[\"codex\"]','sessions/relative-old.jsonl',1)",
            rusqlite::params![now_ms - 90_000],
        )
        .unwrap();
    };

    let run_open = |db_path: &std::path::Path, home: &std::path::Path, t: i64| -> u64 {
        let mut cfg = AppConfig::default();
        cfg.antigravity.enabled = false;
        cfg.codex.codex_home = Some(home.to_path_buf());
        let mut eng = QuotaEngine::new(
            cfg,
            dir.path().join("cfg.toml"),
            dir.path().join("fetched.toml"),
            Ledger::open(db_path).unwrap(),
        )
        .unwrap();
        let (_, vm, _, _) = eng.refresh_once_at(true, t).unwrap();
        vm.providers[1].windows.all_time.total_input_tokens
    };

    // Order 1: Open A first, then B
    let db_ab = dir.path().join("mixed-ab.sqlite");
    seed_mixed_db(&db_ab);
    assert_eq!(run_open(&db_ab, &home_a, now_ms), 200_000);
    assert_eq!(
        run_open(&db_ab, &home_b, now_ms + 1_000),
        400_000,
        "opening A then B must NOT leak 75k relative-path event into B (475k)"
    );

    // Order 2: Open B first, then A
    let db_ba = dir.path().join("mixed-ba.sqlite");
    seed_mixed_db(&db_ba);
    assert_eq!(run_open(&db_ba, &home_b, now_ms), 400_000);
    assert_eq!(
        run_open(&db_ba, &home_a, now_ms + 1_000),
        200_000,
        "opening B then A must NOT leak 75k relative-path event into A (275k)"
    );

    // Verify 75k row is quarantined in 'legacy-ambiguous' in BOTH ledgers
    for p in [&db_ab, &db_ba] {
        let conn = Connection::open(p).unwrap();
        let sk: String = conn
            .query_row(
                "SELECT scope_key FROM usage_events WHERE id = 'cdx:rel-75k'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sk, "legacy-ambiguous");
    }
}

#[test]
fn legacy_rolling_archive_with_null_plan_tier_backfills_and_stays_rolling_after_14d_prune() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy-rolling-null-plan.sqlite");
    let now_ms = ts("2026-11-25T15:00:00Z");
    let obs_old = now_ms - 14 * 86_400_000 + 5 * 60_000;
    let obs_cur = now_ms - 3_600_000; // 1h ago, 50% used, plan_tier = 'pro'
    let cycle_start = obs_old + WEEKLY_MS;
    let cycle_end = cycle_start + WEEKLY_MS;

    // Seed a genuine pre-PK-upgrade ledger where `plan_tier` column exists as NULL (exact previous
    // revision schema!) with 1 rolling archive row and ONLY 1 surviving 'pro' rolling snapshot after 14d prune!
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE usage_events (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, scope_key TEXT NOT NULL DEFAULT 'default',
                source TEXT NOT NULL, session_id TEXT NOT NULL, session_title TEXT,
                timestamp_ms INTEGER NOT NULL, model TEXT NOT NULL, service_tier TEXT NOT NULL,
                uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
                cache_write_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL, duration_ms REAL, output_duration_ms REAL,
                response_end_ms INTEGER, response_received_at_ms INTEGER,
                limit_ids_json TEXT NOT NULL, source_path TEXT NOT NULL, source_line INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE quota_snapshots (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, scope_key TEXT NOT NULL DEFAULT 'default',
                bucket_id TEXT NOT NULL, bucket_label TEXT, bucket_kind TEXT NOT NULL,
                source_kind TEXT NOT NULL, is_account_primary INTEGER NOT NULL,
                plan_tier TEXT, window_kind TEXT NOT NULL, window_duration_mins INTEGER,
                used_percent REAL, reset_at_ms INTEGER, disabled INTEGER NOT NULL DEFAULT 0,
                observed_at_ms INTEGER NOT NULL, source_path TEXT
            ) STRICT;
            CREATE TABLE weekly_cycle_archive (
                provider TEXT NOT NULL, scope_key TEXT NOT NULL DEFAULT 'default',
                bucket_id TEXT NOT NULL, cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL, max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL, cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL, inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER, updated_at_ms INTEGER NOT NULL,
                window_mode TEXT NOT NULL DEFAULT 'fixed',
                plan_tier TEXT,
                PRIMARY KEY (provider, scope_key, bucket_id, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY, provider TEXT NOT NULL, scope_key TEXT NOT NULL DEFAULT 'default',
                file_identity TEXT NOT NULL, mtime_ms INTEGER NOT NULL, byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL, parser_state_json TEXT, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO weekly_cycle_archive VALUES ('codex','default','codex',?1,?2,50.0,200000,0.0,0.4,0.8,400000,?3,'rolling',NULL)",
            rusqlite::params![cycle_start, cycle_end, now_ms],
        )
        .unwrap();
        // Only 1 surviving rolling snapshot after 14-day prune (with plan_tier = 'pro')
        conn.execute(
            "INSERT INTO quota_snapshots VALUES ('cdx:surviving-roll','codex','default','codex',NULL,'account','rollout',1,'pro','weekly',10080,50.0,?1,0,?2,NULL)",
            rusqlite::params![obs_cur + WEEKLY_MS, obs_cur],
        )
        .unwrap();
        // 100k at [obs_cur - 7d .. now - 7d] + 100k at obs_cur - 1h = 200k inside rolling [obs_cur - 7d, obs_cur]
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:ev-front','codex','default','rollout','s1',NULL,?1,'gpt-6.2-sol','standard',100000,0,0,0,0,NULL,NULL,NULL,NULL,'[\"codex\"]','r.jsonl',1)",
            rusqlite::params![now_ms - WEEKLY_MS - 30 * 60_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:ev-recent','codex','default','rollout','s1',NULL,?1,'gpt-6.2-sol','standard',100000,0,0,0,0,NULL,NULL,NULL,NULL,'[\"codex\"]','r.jsonl',2)",
            rusqlite::params![obs_cur - 3_600_000],
        )
        .unwrap();
    }

    // Open with new schema -> migrates PK + backfills `plan_tier = 'pro'` from surviving snapshot!
    let mut ledger = Ledger::open(&db_path).unwrap();
    let cycles_after_open = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(cycles_after_open.len(), 1);
    assert_eq!(
        cycles_after_open[0].plan_tier.as_deref(),
        Some("pro"),
        "legacy NULL plan_tier archive must backfill to 'pro' from surviving cycle snapshot"
    );

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(
        &mut ledger,
        &pricing,
        &cfg,
        &HashMap::new(),
        1,
        now_ms + 10 * 60_000,
    )
    .unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(
        cdx.weekly_quota.as_ref().unwrap().window_mode,
        "rolling",
        "upgraded rolling archive must keep rolling mode instead of degrading to fixed"
    );
    assert_eq!(
        cdx.capacity.inferred_full_week_input_tokens,
        Some(400_000),
        "rolling capacity inference must remain 400k, NOT drop to 200k"
    );
    let cycles_after_refresh = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(
        cycles_after_refresh.len(),
        1,
        "upgraded rolling archive must stay 1 row, NOT split into 2"
    );
}

#[test]
fn legacy_mixed_absolute_a_and_relative_b_never_merges_b_into_a() {
    let dir = tempdir().unwrap();
    let home_a = dir.path().join("home-a");
    let home_b = dir.path().join("home-b");
    fs::create_dir_all(home_a.join("sessions")).unwrap();
    fs::create_dir_all(home_b.join("sessions")).unwrap();

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let reset_5h = (now + chrono::Duration::hours(4)).timestamp();
    let path_a_del = home_a
        .join("sessions")
        .join("rollout-2026-11-29-11111111-2222-3333-4444-aaaaaaaaaaaa.jsonl");

    let seed_db = |db_path: &std::path::Path| {
        let conn = Connection::open(db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE usage_events (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, source TEXT NOT NULL,
                session_id TEXT NOT NULL, session_title TEXT, timestamp_ms INTEGER NOT NULL,
                model TEXT NOT NULL, service_tier TEXT NOT NULL,
                uncached_input_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
                cache_write_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL, duration_ms REAL, output_duration_ms REAL,
                response_end_ms INTEGER, response_received_at_ms INTEGER,
                limit_ids_json TEXT NOT NULL, source_path TEXT NOT NULL, source_line INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE quota_snapshots (
                id TEXT PRIMARY KEY, provider TEXT NOT NULL, bucket_id TEXT NOT NULL,
                bucket_label TEXT, bucket_kind TEXT NOT NULL, source_kind TEXT NOT NULL,
                is_account_primary INTEGER NOT NULL, plan_tier TEXT, window_kind TEXT NOT NULL,
                window_duration_mins INTEGER, used_percent REAL, reset_at_ms INTEGER,
                disabled INTEGER NOT NULL DEFAULT 0, observed_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE weekly_cycle_archive (
                provider TEXT NOT NULL, bucket_id TEXT NOT NULL, cycle_start_ms INTEGER NOT NULL,
                cycle_end_ms INTEGER NOT NULL, max_used_percent REAL NOT NULL,
                used_input_tokens INTEGER NOT NULL, cache_hit_rate_pct REAL NOT NULL,
                used_cost_usd REAL NOT NULL, inferred_full_week_usd REAL,
                inferred_full_week_input_tokens INTEGER, updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (provider, bucket_id, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY, provider TEXT NOT NULL, file_identity TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL, byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL, parser_state_json TEXT, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
        // A has an absolute path record (200k), while B ONLY has a relative path record (400k)!
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:a-abs','codex','rollout','sa',NULL,?1,'gpt-6.2-sol','standard',200000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 120_000, path_a_del.to_string_lossy().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:b-rel','codex','rollout','sb',NULL,?1,'gpt-6.2-sol','standard',400000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]','home-b/sessions/rollout-b.jsonl',1)",
            rusqlite::params![now_ms - 60_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO quota_snapshots VALUES ('cdx:q-ambig','codex','codex',NULL,'account','rollout',1,'plus','five_hour',300,72.0,?1,0,?2)",
            rusqlite::params![reset_5h * 1_000, now_ms - 10_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO weekly_cycle_archive VALUES ('codex','codex',?1,?2,40.0,200000,50.0,10.0,25.0,500000,?3)",
            rusqlite::params![now_ms - 14 * 86_400_000, now_ms - 7 * 86_400_000, now_ms - 7 * 86_400_000],
        )
        .unwrap();
    };

    let run_open = |db_path: &std::path::Path, home: &std::path::Path, t: i64| {
        let mut cfg = AppConfig::default();
        cfg.antigravity.enabled = false;
        cfg.codex.codex_home = Some(home.to_path_buf());
        let mut eng = QuotaEngine::new(
            cfg,
            dir.path().join("cfg.toml"),
            dir.path().join("fetched.toml"),
            Ledger::open(db_path).unwrap(),
        )
        .unwrap();
        let (_, vm, _, _) = eng.refresh_once_at(true, t).unwrap();
        vm.providers[1].clone()
    };

    // Order 1: Open A first, then B
    let db_ab = dir.path().join("mixed-abs-rel-ab.sqlite");
    seed_db(&db_ab);
    let view_a1 = run_open(&db_ab, &home_a, now_ms);
    assert_eq!(
        view_a1.windows.all_time.total_input_tokens, 200_000,
        "A must stay 200,000 and NEVER steal B's 400,000 relative-path history (would be 600,000)"
    );
    assert!(view_a1.five_hour_quota.is_none());
    assert!(view_a1.anti_nerf.history_weeks.is_empty());
    let view_b1 = run_open(&db_ab, &home_b, now_ms + 1_000);
    assert_eq!(view_b1.windows.all_time.total_input_tokens, 0);

    // Order 2: Open B first, then A
    let db_ba = dir.path().join("mixed-abs-rel-ba.sqlite");
    seed_db(&db_ba);
    let view_b2 = run_open(&db_ba, &home_b, now_ms);
    assert_eq!(view_b2.windows.all_time.total_input_tokens, 0);
    let view_a2 = run_open(&db_ba, &home_a, now_ms + 1_000);
    assert_eq!(
        view_a2.windows.all_time.total_input_tokens, 200_000,
        "opening B first then A must ALSO keep A at 200,000 (order-independent)"
    );
    assert!(view_a2.five_hour_quota.is_none());
    assert!(view_a2.anti_nerf.history_weeks.is_empty());

    // B's relative-path event MUST be quarantined in 'legacy-ambiguous' in BOTH ledgers!
    for p in [&db_ab, &db_ba] {
        let conn = Connection::open(p).unwrap();
        let sk: String = conn
            .query_row(
                "SELECT scope_key FROM usage_events WHERE id = 'cdx:b-rel'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sk, "legacy-ambiguous");
    }

    // Also verify default location (`is_default_location = true`) does NOT steal unrooted-only rows!
    let mut only_rel = Ledger::open_in_memory().unwrap();
    only_rel
        .execute_raw_for_test(&format!(
            "INSERT INTO usage_events VALUES ('cdx:only-rel','codex','default','rollout','srel',NULL,{now_ms},'gpt-6.2-sol','standard',400000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]','home-b/sessions/r.jsonl',1);"
        ))
        .unwrap();
    assert!(!only_rel
        .adopt_legacy_default_scope(ProviderId::Codex, "cdx-default-scope", &[home_a], true)
        .unwrap());
    assert!(only_rel
        .load_usage_events_scoped(Some(ProviderId::Codex), Some("cdx-default-scope"), None)
        .unwrap()
        .is_empty());
}

#[test]
fn legacy_scoped_relative_cursor_migrates_on_rewrite_and_heals_duplicate_cursors() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("cdx-old-rel.sqlite");
    let codex_home = dir.path().join("cdx-home");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let fname = "rollout-2026-11-30-11111111-2222-3333-4444-888888888888.jsonl";
    let rollout = sessions.join(fname);

    let line_10k = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    let line_20k = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":20000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":20000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    assert_eq!(line_10k.len(), line_20k.len());
    fs::write(&rollout, line_10k).unwrap();

    let mut provider = CodexProvider::with_home(codex_home.clone());
    let scope = provider.scope_key();
    let rel_src = format!(r".\cdx-home\sessions\{fname}");
    let old_cp_key = format!("cdx:{scope}:{rel_src}");
    let now_ms = Utc::now().timestamp_millis();

    // Case A: Old build wrote relative source_path & relative cursor into `scope`
    {
        let ledger = Ledger::open(&db_path).unwrap();
        ledger
            .execute_raw_for_test(&format!(
                "INSERT INTO usage_events VALUES ('cdx:{scope}:old10k','codex','{scope}','rollout','11111111-2222-3333-4444-888888888888',NULL,{now_ms},'gpt-6.2-sol','standard',10000,0,0,100,0,NULL,NULL,NULL,NULL,'[\"codex\"]','{rel_src}',1);
                 INSERT INTO scan_checkpoints VALUES ('{old_cp_key}','codex','{scope}','{rel_src}:12345',1,{},1,NULL,{now_ms});",
                line_10k.len()
            ))
            .unwrap();
    }

    // Same-length rewrite 10k -> 20k before opening with new build
    fs::write(&rollout, line_20k).unwrap();
    File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let mut ledger = Ledger::open(&db_path).unwrap();
    let out = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(out.changed);
    let sum: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&scope), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum, 20_000,
        "legacy relative cursor must migrate and replace 10k with 20k (NOT 30k)"
    );
    assert!(
        ledger.get_checkpoint(&old_cp_key).unwrap().is_none(),
        "old relative cursor must not remain alongside canonical cursor"
    );

    // Case B: Intermediate buggy run already created TWO cursors (relative + canonical) AND 30k
    // duplicated rows. Remove the migration marker to model that older ledger.
    ledger
        .execute_raw_for_test(&format!(
            "DELETE FROM ledger_meta WHERE key = 'scope_paths_v1:codex:{scope}';
             INSERT INTO usage_events VALUES ('cdx:{scope}:stale10k','codex','{scope}','rollout','11111111-2222-3333-4444-888888888888',NULL,{now_ms},'gpt-6.2-sol','standard',10000,0,0,100,0,NULL,NULL,NULL,NULL,'[\"codex\"]','{rel_src}',1);
             INSERT INTO scan_checkpoints VALUES ('{old_cp_key}','codex','{scope}','{rel_src}:12345',1,{},1,NULL,{now_ms});",
            line_10k.len()
        ))
        .unwrap();
    let out_heal = provider
        .collect_incremental(&mut ledger, now_ms + 6_000)
        .unwrap();
    assert!(out_heal.changed);
    let sum_healed: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&scope), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum_healed, 20_000,
        "duplicate relative + canonical cursors must self-heal from 30,000 back to 20,000"
    );
    assert!(ledger.get_checkpoint(&old_cp_key).unwrap().is_none());
    let marker_exists: bool = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM ledger_meta WHERE key = ?1)",
            [format!("scope_paths_v1:codex:{scope}")],
            |row| row.get(0),
        )
        .unwrap();
    assert!(marker_exists);
    let unchanged = provider
        .collect_incremental(&mut Ledger::open(&db_path).unwrap(), now_ms + 7_000)
        .unwrap();
    assert!(!unchanged.changed);
}

#[test]
fn ledger_open_and_scope_normalization_do_not_touch_unrelated_scope_50k_rows() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("perf-50k.sqlite");
    let home_a = dir.path().join("home-a");
    let home_b = dir.path().join("home-b");
    fs::create_dir_all(home_a.join("sessions")).unwrap();
    fs::create_dir_all(home_b.join("sessions")).unwrap();

    let scope_a = CodexProvider::with_home(home_a.clone()).scope_key();
    let scope_b = CodexProvider::with_home(home_b.clone()).scope_key();
    let canonical_a = format!(
        "{}/sessions/rollout-2026-11-30-11111111-2222-3333-4444-aaaaaaaaaaaa.jsonl",
        quota_core::providers::normalize_prefix_path(&home_a)
    );
    let now_ms = Utc::now().timestamp_millis();

    // Seed 50,000 rows in `scope_a` (all pointing to 1 canonical file)
    {
        let _init = Ledger::open(&db_path).unwrap();
    }
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO usage_events VALUES (?1,'codex',?2,'rollout','sa',NULL,?3,'gpt-6.2-sol','standard',100,0,0,10,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?4,?5)",
                )
                .unwrap();
            for i in 0..50_000i64 {
                stmt.execute(rusqlite::params![
                    format!("cdx:{scope_a}:e{i}"),
                    &scope_a,
                    now_ms - i,
                    &canonical_a,
                    i + 1
                ])
                .unwrap();
            }
        }
        tx.commit().unwrap();
    }

    // Opening ledger + running scope_b normalization (and scope_a fast path) must stay fast!
    let t0 = std::time::Instant::now();
    let mut ledger = Ledger::open(&db_path).unwrap();
    ledger
        .normalize_scope_paths_and_checkpoints(ProviderId::Codex, &scope_b, &[home_b])
        .unwrap();
    ledger
        .normalize_scope_paths_and_checkpoints(ProviderId::Codex, &scope_a, &[home_a])
        .unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < StdDuration::from_millis(500),
        "opening and normalizing 50k canonical rows took {:?}, expected well under 500ms",
        elapsed
    );
}

#[test]
fn weekly_backfill_ignores_plan_observed_after_archive_cycle_end() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("ledger.sqlite");
    let start = ts("2026-11-20T00:00:00Z");
    let end = start + WEEKLY_MS;
    {
        let mut ledger = Ledger::open(&db).unwrap();
        ledger
            .upsert_weekly_cycle(&quota_core::model::WeeklyCycleRecord {
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                cycle_start_ms: start,
                cycle_end_ms: end,
                max_used_percent: 20.0,
                used_input_tokens: 100_000,
                used_total_tokens: None,
                cache_hit_rate_pct: 0.0,
                used_cost_usd: 1.0,
                inferred_full_week_usd: Some(5.0),
                inferred_full_week_input_tokens: Some(500_000),
                inferred_full_week_total_tokens: None,
                updated_at_ms: end + 120_000,
                window_mode: "rolling".into(),
                plan_tier: None,
                ..Default::default()
            })
            .unwrap();
        ledger
            .upsert_quota_snapshots(&[QuotaSnapshot {
                id: "next-cycle-plan".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(5.0),
                reset_at_ms: Some(end + 60_000 + WEEKLY_MS),
                disabled: false,
                observed_at_ms: end + 60_000,
                source_path: None,
            }])
            .unwrap();
    }

    let ledger = Ledger::open(&db).unwrap();
    let archive = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(archive.len(), 1);
    assert_eq!(archive[0].plan_tier, None);
}
