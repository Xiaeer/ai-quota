use chrono::Utc;
use quota_core::config::AppConfig;
use quota_core::ledger::Ledger;
use quota_core::model::{ProviderId, QuotaBucketKind, ServiceTier, WindowKind};
use quota_core::providers::codex::{
    open_logs_sqlite_isolated_copy, parse_structured_quota_headers, CodexParserState,
    CodexProvider, JsonlLineBuffer,
};
use quota_core::providers::QuotaProvider;
use quota_core::providers::{file_anchor_hash, sha256_hex, verify_file_anchor_after_scan};
use quota_core::watcher::QuotaEngine;
use rusqlite::Connection;
use std::fs::{self, File};
use std::time::{Duration as StdDuration, SystemTime};
use tempfile::tempdir;

mod common;
use common::ts;

#[test]
fn codex_parser_suppresses_subagent_replay_dedups_totals_and_computes_output_tps() {
    let mut parser = CodexParserState::default();
    let lines = [
        // Subagent spawn starts in suppressing_replay phase
        r#"{"type":"session_meta","payload":{"source":{"subagent":{"thread_spawn":{}}}}}"#,
        // Replayed parent token_count MUST be suppressed
        r#"{"timestamp":"2026-11-20T10:00:00Z","type":"event_msg","payload":{"type":"token_count","model":"gpt-6.2-sol","info":{"last_token_usage":{"input_tokens":50000,"cached_input_tokens":40000,"output_tokens":1000},"total_token_usage":{"input_tokens":50000,"cached_input_tokens":40000,"output_tokens":1000}}}}"#,
        // Trigger turn transitions to live
        r#"{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}"#,
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.2-sol","service_tier":"priority"}}"#,
        r#"{"timestamp":"2026-11-20T10:01:10Z","type":"response_item","payload":{"type":"message","role":"assistant","id":"msg1","internal_chat_message_metadata_passthrough":{"create_time":1795168862.0,"turn_id":"t1"}}}"#,
        // Live token_count with reasoning tokens -> non-reasoning = 1000 - 200 = 800 tokens over 8.0s = 100 t/s
        r#"{"timestamp":"2026-11-20T10:01:11Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100000,"cached_input_tokens":80000,"cache_write_input_tokens":5000,"output_tokens":1000,"reasoning_output_tokens":200},"total_token_usage":{"input_tokens":150000,"cached_input_tokens":120000,"output_tokens":2000}},"rate_limits":{"limit_id":"codex","plan_type":"plus","primary":{"used_percent":20,"window_minutes":300,"resets_at":1795186800},"secondary":{"used_percent":10,"window_minutes":10080,"resets_at":1795773600}}}}"#,
        // Repeated identical cumulative total_token_usage must skip usage event but keep rate_limits snapshot!
        r#"{"timestamp":"2026-11-20T10:01:15Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100000,"cached_input_tokens":80000,"cache_write_input_tokens":5000,"output_tokens":1000,"reasoning_output_tokens":200},"total_token_usage":{"input_tokens":150000,"cached_input_tokens":120000,"output_tokens":2000}},"rate_limits":{"limit_id":"codex","plan_type":"plus","primary":{"used_percent":21,"window_minutes":300,"resets_at":1795186800}}}}"#,
    ];

    let mut all_events = Vec::new();
    let mut all_snaps = Vec::new();
    for (idx, l) in lines.iter().enumerate() {
        let parsed = parser.parse_line(
            l,
            "rollout-2026-11-20-11111111-2222-3333-4444-555555555555.jsonl",
            (idx + 1) as u64,
        );
        assert!(!parsed.malformed);
        all_events.extend(parsed.events);
        all_snaps.extend(parsed.snapshots);
    }

    assert_eq!(all_events.len(), 1);
    let ev = &all_events[0];
    assert_eq!(ev.service_tier, ServiceTier::Fast); // "priority" -> Fast
    assert_eq!(ev.uncached_input_tokens, 15_000); // 100k - 80k - 5k
    assert_eq!(ev.cache_read_tokens, 80_000);
    assert_eq!(ev.cache_write_tokens, 5_000);
    assert_eq!(ev.non_reasoning_output_tokens(), 800);
    // 10:01:10 (1795168870000) - 1795168862000 = 8000ms
    let (tps_toks, tps_secs) = ev.primary_tps_sample().unwrap();
    assert_eq!(tps_toks, 800);
    assert!((tps_secs - 8.0).abs() < 1e-6);

    // First token_count produced 2 windows + second produced 1 window = 3 snapshots
    assert_eq!(all_snaps.len(), 3);
}

#[test]
fn codex_jsonl_buffer_protects_against_oversized_lines() {
    let mut buf = JsonlLineBuffer::new(64, 128);
    let huge = format!(
        "{{\"type\":\"token_count\",\"pad\":\"{}\"}}\n",
        "x".repeat(200)
    );
    let mut oversized = 0usize;
    buf.push(huge.as_bytes(), 0, |line, _| {
        if line.is_none() {
            oversized += 1;
        }
    });
    assert_eq!(oversized, 1);
}

#[test]
fn codex_logs2_sqlite_is_strictly_readonly_and_parses_headers() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    let db_path = codex_home.join("logs_2.sqlite");

    let now_secs = Utc::now().timestamp();
    let reset_5h = now_secs + 7_200;
    let reset_wk = now_secs + 400_000;

    // Create synthetic logs_2.sqlite
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);",
        )
        .unwrap();
        let body = format!(
            r#"headers={{"x-codex-active-limit":"premium","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"45","x-codex-primary-reset-at":"{reset_5h}","x-codex-secondary-window-minutes":"10080","x-codex-secondary-used-percent":"18","x-codex-secondary-reset-at":"{reset_wk}"}}"#
        );
        conn.execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (1, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 10, body],
        )
        .unwrap();
    }

    let mtime_before = fs::metadata(&db_path).unwrap().modified().unwrap();
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home.clone());
    let now_ms = Utc::now().timestamp_millis();

    let out1 = provider.collect_incremental(&mut ledger, now_ms).unwrap();
    assert!(out1.changed);
    assert_eq!(out1.snapshots.len(), 2);
    assert!(out1.snapshots.iter().all(|s| s.is_account_primary));
    // Verify strictly read-only: no WAL created and mtime untouched
    assert!(!codex_home.join("logs_2.sqlite-wal").exists());
    assert_eq!(
        fs::metadata(&db_path).unwrap().modified().unwrap(),
        mtime_before
    );

    // Second scan with no new rows takes fast path and reports unchanged
    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(!out2.changed);

    // Verify direct header parser handles secondary model bucket prefixes too
    let multi = parse_structured_quota_headers(
        r#"{"x-codex-active-limit":"codex","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"12","x-codex-bengalfox-primary-window-minutes":"300","x-codex-bengalfox-primary-used-percent":"50"}"#,
        now_ms,
    );
    assert_eq!(multi.len(), 2);
    assert!(multi
        .iter()
        .any(|s| s.bucket_id == "codex_bengalfox" && s.bucket_kind == QuotaBucketKind::Model));
}

#[test]
fn codex_logs2_wal_mode_creates_zero_sidecars_and_reads_uncommitted_wal() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    let db_path = codex_home.join("logs_2.sqlite");

    let now_secs = Utc::now().timestamp();
    let reset_5h = now_secs + 7_200;
    let reset_wk = now_secs + 400_000;

    // P1-1 Case A: WAL-mode DB cleanly closed (header is WAL, no -wal/-shm files present)
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);",
        )
        .unwrap();
        let body = format!(
            r#"headers={{"x-codex-active-limit":"premium","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"22","x-codex-primary-reset-at":"{reset_5h}"}}"#
        );
        conn.execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (1, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 30, body],
        )
        .unwrap();
    }

    assert!(!codex_home.join("logs_2.sqlite-wal").exists());
    assert!(!codex_home.join("logs_2.sqlite-shm").exists());
    let bytes_before = fs::read(&db_path).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home.clone());
    let now_ms = Utc::now().timestamp_millis();

    let out1 = provider.collect_incremental(&mut ledger, now_ms).unwrap();
    assert!(out1.changed);
    assert_eq!(out1.snapshots.len(), 1);
    assert_eq!(out1.snapshots[0].used_percent, Some(22.0));
    // Strictly zero writes or sidecar creation in codex_home
    assert!(!codex_home.join("logs_2.sqlite-wal").exists());
    assert!(!codex_home.join("logs_2.sqlite-shm").exists());
    assert_eq!(fs::read(&db_path).unwrap(), bytes_before);

    // P1-1 Case B: Active writer holds an uncommitted WAL frame (wal_autocheckpoint = 0)
    let active_conn = Connection::open(&db_path).unwrap();
    active_conn
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    let body2 = format!(
        r#"headers={{"x-codex-active-limit":"premium","x-codex-plan-type":"plus","x-codex-secondary-window-minutes":"10080","x-codex-secondary-used-percent":"31","x-codex-secondary-reset-at":"{reset_wk}"}}"#
    );
    active_conn
        .execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (2, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 5, body2],
        )
        .unwrap();
    assert!(codex_home.join("logs_2.sqlite-wal").exists());

    // Isolated temp copy must copy both main DB and -wal and see row 2 while writer is open
    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(out2.changed);
    assert!(
        out2.snapshots
            .iter()
            .any(|s| s.window_kind == WindowKind::Weekly && s.used_percent == Some(31.0)),
        "uncommitted WAL row must be visible via isolated temp copy"
    );
    drop(active_conn);
}

#[test]
fn codex_atomic_commit_and_logs2_error_never_advance_cursors() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    let rollout = sessions.join("rollout-2026-11-20-11111111-2222-3333-4444-555555555555.jsonl");
    let rollout_content = concat!(
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.2-sol"}}"#,
        "\n",
        r#"{"timestamp":"2026-11-20T10:01:10Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":50000,"cached_input_tokens":30000,"output_tokens":1000},"total_token_usage":{"input_tokens":50000,"cached_input_tokens":30000,"output_tokens":1000}}}}"#,
        "\n"
    );
    fs::write(&rollout, rollout_content).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home.clone());
    let now_ms = Utc::now().timestamp_millis();

    // P1-2 Part A: Rollout usage write failure rolls back rollout checkpoint
    ledger
        .execute_raw_for_test(
            "CREATE TRIGGER fail_cdx_usage BEFORE INSERT ON usage_events BEGIN SELECT RAISE(ABORT, 'usage fail'); END;",
        )
        .unwrap();
    assert!(provider.collect_incremental(&mut ledger, now_ms).is_err());
    ledger
        .execute_raw_for_test("DROP TRIGGER fail_cdx_usage;")
        .unwrap();

    let out_recover_usage = provider
        .collect_incremental(&mut ledger, now_ms + 1_000)
        .unwrap();
    assert!(out_recover_usage.changed);
    let evs = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].uncached_input_tokens, 20_000);

    // P1-2 Part B: Snapshot write failure rolls back logs_2 max_id cursor
    let db_path = codex_home.join("logs_2.sqlite");
    let now_secs = Utc::now().timestamp();
    let reset_5h = now_secs + 7_200;
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);",
        )
        .unwrap();
        let body = format!(
            r#"headers={{"x-codex-active-limit":"codex","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"40","x-codex-primary-reset-at":"{reset_5h}"}}"#
        );
        conn.execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (1, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 10, body],
        )
        .unwrap();
    }
    ledger
        .execute_raw_for_test(
            "CREATE TRIGGER fail_cdx_snaps BEFORE INSERT ON quota_snapshots BEGIN SELECT RAISE(ABORT, 'snap fail'); END;",
        )
        .unwrap();
    assert!(provider
        .collect_incremental(&mut ledger, now_ms + 2_000)
        .is_err());
    ledger
        .execute_raw_for_test("DROP TRIGGER fail_cdx_snaps;")
        .unwrap();

    let out_recover_snap = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(out_recover_snap.changed);
    let snaps = ledger
        .load_quota_snapshots_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].used_percent, Some(40.0));

    // P1-2 Part C: Incompatible logs_2 schema query error must NOT advance max_id cursor
    let bad_home = dir.path().join(".codex-bad-schema");
    fs::create_dir_all(bad_home.join("sessions")).unwrap();
    let bad_db = bad_home.join("logs_2.sqlite");
    {
        let conn = Connection::open(&bad_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, target TEXT);
             INSERT INTO logs (id, ts, target) VALUES (10, 1795000000, 'codex_http_client::client');",
        )
        .unwrap();
    }
    let mut bad_provider = CodexProvider::with_home(bad_home.clone());
    let out_err = bad_provider
        .collect_incremental(&mut ledger, now_ms + 4_000)
        .unwrap();
    assert!(!out_err.changed);
    assert!(
        !out_err.diagnostics.warnings.is_empty(),
        "schema query error must emit diagnostic warning"
    );

    // Repair logs_2 schema with row id=10 -> must recover because max_id was NEVER advanced!
    fs::remove_file(&bad_db).unwrap();
    {
        let conn = Connection::open(&bad_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);",
        )
        .unwrap();
        let body = format!(
            r#"headers={{"x-codex-active-limit":"codex","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"55","x-codex-primary-reset-at":"{reset_5h}"}}"#
        );
        conn.execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (10, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 5, body],
        )
        .unwrap();
    }
    File::options()
        .write(true)
        .open(&bad_db)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let out_fixed = bad_provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(out_fixed.changed);
    assert_eq!(out_fixed.snapshots.len(), 1);
    assert_eq!(out_fixed.snapshots[0].used_percent, Some(55.0));
}

#[test]
fn codex_same_length_rewrite_duplicate_fingerprint_and_malformed_cli_session_meta() {
    // P2-1 Part A: Same-ms identical per-request tokens with incrementing cumulative total -> 2 distinct events
    let mut parser = CodexParserState::default();
    let same_ms_lines = [
        r#"{"timestamp":"2026-11-20T10:00:00.000Z","type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
        r#"{"timestamp":"2026-11-20T10:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10000,"cached_input_tokens":5000,"output_tokens":200},"total_token_usage":{"input_tokens":10000,"cached_input_tokens":5000,"output_tokens":200}}}}"#,
        r#"{"timestamp":"2026-11-20T10:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10000,"cached_input_tokens":5000,"output_tokens":200},"total_token_usage":{"input_tokens":20000,"cached_input_tokens":10000,"output_tokens":400}}}}"#,
    ];
    let mut parsed_evs = Vec::new();
    for (idx, l) in same_ms_lines.iter().enumerate() {
        parsed_evs.extend(
            parser
                .parse_line(l, "rollout-dup.jsonl", idx as u64 + 1)
                .events,
        );
    }
    assert_eq!(parsed_evs.len(), 2);
    assert_ne!(parsed_evs[0].id, parsed_evs[1].id);
    let mut dup_ledger = Ledger::open_in_memory().unwrap();
    dup_ledger.upsert_usage_events(&parsed_evs).unwrap();
    assert_eq!(
        dup_ledger
            .load_usage_events(Some(ProviderId::Codex), None)
            .unwrap()
            .len(),
        2
    );

    // P2-2: Truncated non-subagent session_meta with thread_source:"cli" MUST stay Live
    let mut cli_parser = CodexParserState::default();
    let bad_cli_meta = r#"{"type":"session_meta","payload":{"thread_source":"cli""#;
    let res_meta = cli_parser.parse_line(bad_cli_meta, "rollout-cli.jsonl", 1);
    assert!(res_meta.malformed);
    let res_tok = cli_parser.parse_line(
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"event_msg","payload":{"type":"token_count","model":"gpt-6.2-sol","info":{"last_token_usage":{"input_tokens":8000,"cached_input_tokens":0,"output_tokens":400},"total_token_usage":{"input_tokens":8000,"cached_input_tokens":0,"output_tokens":400}}}}"#,
        "rollout-cli.jsonl",
        2,
    );
    assert_eq!(
        res_tok.events.len(),
        1,
        "truncated cli session_meta must NOT suppress subsequent token usage"
    );

    // Truncated subagent session_meta still suppresses replay
    let mut sub_parser = CodexParserState::default();
    let bad_sub_meta = r#"{"type":"session_meta","payload":{"thread_source":"subagent""#;
    let _ = sub_parser.parse_line(bad_sub_meta, "rollout-sub.jsonl", 1);
    let res_sub = sub_parser.parse_line(
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"event_msg","payload":{"type":"token_count","model":"gpt-6.2-sol","info":{"last_token_usage":{"input_tokens":8000,"cached_input_tokens":0,"output_tokens":400},"total_token_usage":{"input_tokens":8000,"cached_input_tokens":0,"output_tokens":400}}}}"#,
        "rollout-sub.jsonl",
        2,
    );
    assert!(res_sub.events.is_empty());

    // P2-1 Part B: Same-length file rewrite with changed mtime rescans from offset 0
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-2026-11-20-11111111-2222-3333-4444-555555555555.jsonl");
    let line_v1 = concat!(
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"event_msg","payload":{"type":"token_count","model":"gpt-6.2-sol","info":{"last_token_usage":{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":500},"total_token_usage":{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":500}}}}"#,
        "\n"
    );
    let line_v2 = line_v1.replace("10000", "25000");
    assert_eq!(line_v1.len(), line_v2.len());
    fs::write(&rollout, line_v1).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home);
    let now_ms = Utc::now().timestamp_millis();
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );

    fs::write(&rollout, &line_v2).unwrap();
    File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();
    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(out2.changed);
    let evs = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(
        evs.len(),
        1,
        "same-length rewrite must replace old row without double counting"
    );
    assert_eq!(evs[0].uncached_input_tokens, 25_000);
}

#[test]
fn codex_invalid_record_consumes_timing_and_late_http_timing_backfills_incrementally() {
    // P2-4 Part A: Invalid token_count MUST consume/clear pending 6s assistant timing
    let mut parser = CodexParserState::default();
    let lines = [
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.2-sol"}}"#,
        r#"{"timestamp":"2026-11-20T10:01:08Z","type":"response_item","payload":{"type":"message","role":"assistant","id":"m1","internal_chat_message_metadata_passthrough":{"create_time":1795168862.0,"turn_id":"t1"}}}"#,
        // Invalid record: cached_input_tokens (90k) > input_tokens (10k)
        r#"{"timestamp":"2026-11-20T10:01:09Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10000,"cached_input_tokens":90000,"output_tokens":600},"total_token_usage":{"input_tokens":10000,"cached_input_tokens":90000,"output_tokens":600}}}}"#,
        // Subsequent valid record with NO new assistant message MUST NOT inherit the 6s duration!
        r#"{"timestamp":"2026-11-20T10:01:15Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":20000,"cached_input_tokens":5000,"output_tokens":600},"total_token_usage":{"input_tokens":30000,"cached_input_tokens":95000,"output_tokens":1200}}}}"#,
    ];
    let mut events = Vec::new();
    let mut invalid_count = 0usize;
    for (idx, l) in lines.iter().enumerate() {
        let p = parser.parse_line(l, "rollout-timing.jsonl", idx as u64 + 1);
        if p.invalid_record {
            invalid_count += 1;
        }
        events.extend(p.events);
    }
    assert_eq!(invalid_count, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].output_duration_ms, None,
        "valid record after invalid token_count must NOT inherit stale 6s output_duration_ms"
    );

    // P2-4 Part B: Late-arriving HTTP /responses row in logs_2.sqlite backfills response_received_at_ms incrementally
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let tid = "11111111-2222-3333-4444-555555555555";
    let rollout = sessions.join(format!("rollout-2026-11-20-{tid}.jsonl"));
    let rollout_lines = concat!(
        r#"{"timestamp":"2026-11-20T10:01:00Z","type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.2-sol"}}"#,
        "\n",
        r#"{"timestamp":"2026-11-20T10:01:10Z","type":"response_item","payload":{"type":"message","role":"assistant","id":"m1"}}"#,
        "\n",
        r#"{"timestamp":"2026-11-20T10:01:11Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":30000,"cached_input_tokens":10000,"output_tokens":800},"total_token_usage":{"input_tokens":30000,"cached_input_tokens":10000,"output_tokens":800}}}}"#,
        "\n"
    );
    fs::write(&rollout, rollout_lines).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home.clone());
    let now_ms = Utc::now().timestamp_millis();

    // Scan 1: rollout exists, logs_2.sqlite does NOT yet exist
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let evs1 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(evs1.len(), 1);
    assert_eq!(evs1[0].response_received_at_ms, None);
    assert!(evs1[0].duration_ms.is_some());
    assert!(evs1[0].response_end_ms.is_some());

    // Scan 2: HTTP /responses row arrives later in logs_2.sqlite (at 10:01:04.500Z)
    let db_path = codex_home.join("logs_2.sqlite");
    let resp_ts_secs = ts("2026-11-20T10:01:04Z") / 1_000;
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);",
        )
        .unwrap();
        let body = r#"api.path="/responses" http.method="POST" status=200 transport="responses_http" wire_api="responses" model="gpt-6.2-sol" headers={}"#;
        conn.execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (1, ?1, 500000000, ?2, 'codex_http_client::client', ?3)",
            rusqlite::params![resp_ts_secs, tid, body],
        )
        .unwrap();
    }

    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(out2.changed);
    let evs2 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(
        evs2[0].response_received_at_ms,
        Some(resp_ts_secs * 1_000 + 500),
        "late HTTP timing row must incrementally backfill response_received_at_ms"
    );

    // Reverse the arrival order. A new rollout needs the unchanged HTTP database
    // after the cooldown, even if the process restarted before the deadline.
    fs::remove_file(&rollout).unwrap();
    let mut ledger = Ledger::open_in_memory().unwrap();
    provider.collect_automatic(&mut ledger, now_ms).unwrap();
    fs::write(&rollout, rollout_lines).unwrap();
    let first = provider
        .collect_automatic(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert_eq!(first.events[0].response_received_at_ms, None);
    let mut restarted = CodexProvider::with_home(codex_home);
    assert!(
        !restarted
            .collect_automatic(&mut ledger, now_ms + 29_999)
            .unwrap()
            .changed
    );
    let late = restarted
        .collect_automatic(&mut ledger, now_ms + 30_000)
        .unwrap();
    assert_eq!(
        late.events[0].response_received_at_ms,
        Some(resp_ts_secs * 1_000 + 500)
    );
}

#[test]
fn codex_logs2_temp_copy_cleans_up_completely_on_windows_drop() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("logs_2.sqlite");

    // Open WAL-mode DB with active uncommitted frame
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);
             INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (1, 1795000000, 0, 't1', 'other', 'synthetic private line');",
        )
        .unwrap();

    // Open isolated temp copy, verify temp dir exists, then drop and verify ZERO residue on Windows!
    let temp_db = open_logs_sqlite_isolated_copy(&db_path)
        .unwrap()
        .expect("isolated copy opened");
    let temp_dir_path = temp_db.temp_dir_path().to_path_buf();
    assert!(temp_dir_path.exists());
    let row_cnt: i64 = temp_db
        .conn()
        .query_row("SELECT COUNT(1) FROM logs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(row_cnt, 1);

    drop(temp_db);
    assert!(
        !temp_dir_path.exists(),
        "TempLogsDb must close SQLite before removing temp dir so zero DB copy remains on Windows"
    );
    drop(writer);
}

#[test]
fn codex_truncating_original_rollout_preserves_archived_copy_usage() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    let archived = codex_home.join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&archived).unwrap();

    let fname = "rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl";
    let orig_path = sessions.join(fname);
    let arch_path = archived.join(fname);
    let content = concat!(
        r#"{"timestamp":"2026-11-29T10:00:00Z","type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
        "\n",
        r#"{"timestamp":"2026-11-29T10:00:05Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":80000,"cached_input_tokens":20000,"output_tokens":1000},"total_token_usage":{"input_tokens":80000,"cached_input_tokens":20000,"output_tokens":1000}}}}"#,
        "\n"
    );
    fs::write(&orig_path, content).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home);
    let now_ms = Utc::now().timestamp_millis();

    // Scan 1: sessions only -> 1 event
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    assert_eq!(
        ledger
            .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
            .unwrap()
            .len(),
        1
    );

    // Scan 2: copy to archived_sessions -> deduplicates to 1 event
    fs::copy(&orig_path, &arch_path).unwrap();
    let _ = provider
        .collect_incremental(&mut ledger, now_ms + 2_000)
        .unwrap();
    assert_eq!(
        ledger
            .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
            .unwrap()
            .len(),
        1
    );

    // Scan 3: truncate original sessions file while archived copy remains intact!
    fs::write(&orig_path, "").unwrap();
    File::options()
        .write(true)
        .open(&orig_path)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();
    let _ = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    let evs = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(
        evs.len(),
        1,
        "truncating original rollout must NOT delete usage still proven by archived_sessions copy"
    );
    assert_eq!(evs[0].uncached_input_tokens, 60_000);
}

#[test]
fn codex_same_length_rewrite_replaces_stale_quota_snapshot() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let ev_iso = (now - chrono::Duration::seconds(30)).to_rfc3339();
    let reset_5h = (now + chrono::Duration::hours(4)).timestamp();
    let rollout = sessions.join("rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl");

    let v1 = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{ev_iso}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":500}},"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":500}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","primary":{{"used_percent":69,"window_minutes":300,"resets_at":{reset_5h}}}}}}}}}"#
        )
    );
    let v2 = v1.replace(r#""used_percent":69"#, r#""used_percent":19"#);
    assert_eq!(v1.len(), v2.len());
    fs::write(&rollout, &v1).unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.codex_home = Some(codex_home);
    let mut engine = QuotaEngine::new(
        cfg,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();
    let (_, vm1, _, _) = engine.refresh_once_at(true, now_ms).unwrap();
    assert_eq!(
        vm1.providers[1]
            .five_hour_quota
            .as_ref()
            .unwrap()
            .used_percent,
        Some(69.0)
    );

    // Same-length rewrite changing 69% -> 19% at identical timestamp
    fs::write(&rollout, &v2).unwrap();
    File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let (changed, vm2, _, _) = engine.refresh_once_at(false, now_ms + 2_000).unwrap();
    assert!(changed);
    assert_eq!(
        vm2.providers[1]
            .five_hour_quota
            .as_ref()
            .unwrap()
            .used_percent,
        Some(19.0),
        "same-length rewrite must replace old 69% snapshot with 19%"
    );
    let remaining_snaps = engine
        .ledger
        .load_quota_snapshots_scoped(
            Some(ProviderId::Codex),
            Some(&engine.codex_provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(remaining_snaps.len(), 1);
    assert_eq!(remaining_snaps[0].used_percent, Some(19.0));
}

#[test]
fn codex_logs2_rollback_journal_does_not_leak_uncommitted_quota() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    let db_path = codex_home.join("logs_2.sqlite");

    let now_secs = Utc::now().timestamp();
    let reset_5h = now_secs + 7_200;

    // Rollback journal mode (DELETE) with tiny cache_size so uncommitted inserts spill into main DB
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode = DELETE;
             PRAGMA cache_size = 1;
             CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT);
             CREATE TABLE pad (id INTEGER PRIMARY KEY, blob TEXT);",
        )
        .unwrap();

    let committed_body = format!(
        r#"headers={{"x-codex-active-limit":"codex","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"17","x-codex-primary-reset-at":"{reset_5h}"}}"#
    );
    writer
        .execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (1, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 60, committed_body],
        )
        .unwrap();

    // Start an UNCOMMITTED transaction writing 87% quota + padding to spill pages into logs_2.sqlite
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let uncommitted_body = format!(
        r#"headers={{"x-codex-active-limit":"codex","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"87","x-codex-primary-reset-at":"{reset_5h}"}}"#
    );
    writer
        .execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (2, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 10, uncommitted_body],
        )
        .unwrap();
    let big_pad = "p".repeat(8192);
    for i in 1..=20 {
        writer
            .execute(
                "INSERT INTO pad (id, blob) VALUES (?1, ?2)",
                rusqlite::params![i, big_pad],
            )
            .unwrap();
    }
    assert!(
        codex_home.join("logs_2.sqlite-journal").exists(),
        "rollback journal must exist during active spilled transaction"
    );

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home.clone());
    let now_ms = Utc::now().timestamp_millis();

    // Scan during uncommitted transaction: MUST read committed 17%, NEVER uncommitted 87%!
    let out1 = provider.collect_incremental(&mut ledger, now_ms).unwrap();
    assert!(out1.changed);
    let snaps1 = ledger
        .load_quota_snapshots_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(snaps1.len(), 1);
    assert_eq!(
        snaps1[0].used_percent,
        Some(17.0),
        "copying -journal must roll back uncommitted 87% in temp copy"
    );

    // Roll back writer transaction, then commit a real 42% row -> scanner picks up 42%!
    writer.execute_batch("ROLLBACK;").unwrap();
    let committed_42 = format!(
        r#"headers={{"x-codex-active-limit":"codex","x-codex-plan-type":"plus","x-codex-primary-window-minutes":"300","x-codex-primary-used-percent":"42","x-codex-primary-reset-at":"{reset_5h}"}}"#
    );
    writer
        .execute(
            "INSERT INTO logs (id, ts, ts_nanos, thread_id, target, feedback_log_body) VALUES (2, ?1, 0, 't1', 'codex_http_client::client', ?2)",
            rusqlite::params![now_secs - 5, committed_42],
        )
        .unwrap();
    drop(writer);

    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(out2.changed);
    let snaps2 = ledger
        .load_quota_snapshots_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert!(snaps2.iter().any(|s| s.used_percent == Some(42.0)));
    assert!(!snaps2.iter().any(|s| s.used_percent == Some(87.0)));
}

#[test]
fn codex_inplace_longer_rewrite_replaces_old_tokens() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    let rollout = sessions.join("rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl");
    let short_line = concat!(
        r#"{"timestamp":"2026-11-29T10:00:00Z","type":"event_msg","payload":{"type":"token_count","model":"gpt-6.2-sol","info":{"last_token_usage":{"input_tokens":1020,"cached_input_tokens":0,"output_tokens":100},"total_token_usage":{"input_tokens":1020,"cached_input_tokens":0,"output_tokens":100}}}}"#,
        "\n"
    );
    let longer_line = concat!(
        r#"{"timestamp":"2026-11-29T10:00:00Z","type":"event_msg","payload":{"type":"token_count","model":"gpt-6.2-sol","info":{"last_token_usage":{"input_tokens":900000,"cached_input_tokens":0,"output_tokens":100},"total_token_usage":{"input_tokens":900000,"cached_input_tokens":0,"output_tokens":100}}}}"#,
        "\n"
    );
    assert!(longer_line.len() > short_line.len());
    fs::write(&rollout, short_line).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home);
    let now_ms = Utc::now().timestamp_millis();

    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let evs1 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(evs1.len(), 1);
    assert_eq!(evs1[0].uncached_input_tokens, 1_020);

    // Rewrite file in place making it LONGER (1,020 -> 900,000)
    fs::write(&rollout, longer_line).unwrap();
    File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(out2.changed);
    let evs2 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(evs2.len(), 1);
    assert_eq!(
        evs2[0].uncached_input_tokens, 900_000,
        "in-place rewrite making file longer must rescan from 0 and replace 1,020 with 900,000"
    );
}

#[test]
fn codex_large_file_unsampled_middle_rewrite_plus_append_is_rescanned() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl");

    // Build a ~96 KiB rollout file placing the 1,000-token record around byte ~26 KiB
    // (between 16 KiB and 40 KiB — completely missed by 3-window sampling!).
    let pad_line = format!(
        "{{\"timestamp\":\"2026-11-29T10:00:00Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":\"{}\"}}}}\n",
        "x".repeat(900)
    );
    let mut prefix = String::new();
    for _ in 0..27 {
        prefix.push_str(&pad_line);
    }
    let rec_1000 = "{\"timestamp\":\"2026-11-29T10:01:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    let rec_9000 = "{\"timestamp\":\"2026-11-29T10:01:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":9000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":9000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    let mut suffix = String::new();
    for _ in 0..75 {
        suffix.push_str(&pad_line);
    }
    let v1 = format!("{prefix}{rec_1000}{suffix}");
    assert!(v1.len() > 90_000);
    fs::write(&rollout, &v1).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home);
    let now_ms = Utc::now().timestamp_millis();

    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let sum1: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(sum1, 1_000);

    // Rewrite mid-file record (1,000 -> 9,000) AND append a new 2,000-token record!
    let rec_2000 = "{\"timestamp\":\"2026-11-29T10:02:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":2000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":11000,\"cached_input_tokens\":0,\"output_tokens\":200}}}}\n";
    let v2 = format!("{prefix}{rec_9000}{suffix}{rec_2000}");
    fs::write(&rollout, &v2).unwrap();
    File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms + 3_000)
            .unwrap()
            .changed
    );
    let sum2: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum2, 11_000,
        "full prefix SHA-256 must catch mid-file rewrite inside >64 KiB file (9,000 + 2,000 = 11,000)"
    );
}

#[test]
fn intermediate_migrated_ledger_heals_duplicate_archived_rollout_on_open() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("codex-home");
    fs::create_dir_all(home.join("sessions")).unwrap();
    fs::create_dir_all(home.join("archived_sessions")).unwrap();

    let fname = "rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl";
    let old_sessions_path = home.join("sessions").join(fname);
    let archived_path = home.join("archived_sessions").join(fname);
    let ts_str = "2026-11-29T10:00:00Z";
    let ts_ms = ts(ts_str);
    let content = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{ts_str}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":123000,"cached_input_tokens":0,"output_tokens":500,"total_tokens":123500}},"total_token_usage":{{"input_tokens":123000,"cached_input_tokens":0,"output_tokens":500,"total_tokens":123500}}}}}}}}"#
        )
    );
    fs::write(&archived_path, &content).unwrap();

    let scope = CodexProvider::with_home(home.clone()).scope_key();
    let hash = sha256_hex(&format!(
        "{}:{ts_ms}:123000:0:0:500:0:123500",
        fname.to_ascii_lowercase()
    ));
    let legacy_id = format!("cdx:{hash}");
    let scoped_id = format!("cdx:{scope}:{hash}");

    // Case A: Intermediate version already moved legacy ID into `scope` AND scanned archived_sessions
    // into `scoped_id`, leaving `'default'` completely empty (246k duplicated!).
    let db_dup = dir.path().join("intermediate-dup.sqlite");
    {
        let ledger = Ledger::open(&db_dup).unwrap();
        ledger
            .execute_raw_for_test(&format!(
                "
                INSERT INTO usage_events VALUES ('{legacy_id}','codex','{scope}','rollout','11111111-2222-3333-4444-555555555555',NULL,{ts_ms},'gpt-6.2-sol','standard',123000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]','{}',1);
                INSERT INTO usage_events VALUES ('{scoped_id}','codex','{scope}','rollout','11111111-2222-3333-4444-555555555555',NULL,{ts_ms},'gpt-6.2-sol','standard',123000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]','{}',1);
                ",
                old_sessions_path.to_string_lossy().replace('\'', "''"),
                archived_path.to_string_lossy().replace('\'', "''"),
            ))
            .unwrap();
    }
    let mut cfg_a = AppConfig::default();
    cfg_a.antigravity.enabled = false;
    cfg_a.codex.codex_home = Some(home.clone());
    let mut eng_a = QuotaEngine::new(
        cfg_a,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_dup).unwrap(),
    )
    .unwrap();
    let (_, vm_a, _, _) = eng_a.refresh_once_at(true, ts_ms + 60_000).unwrap();
    assert_eq!(
        vm_a.providers[1].windows.all_time.total_input_tokens, 123_000,
        "already-migrated duplicate (legacy + scoped ID) must self-heal to 123k even when default is empty"
    );
    assert_eq!(vm_a.providers[1].windows.all_time.requests, 1);

    // Case B: Intermediate version moved ONLY legacy ID into `scope` (default is empty), and
    // archived_sessions has NOT been scanned yet -> re-keyed on open so scan deduplicates to 123k!
    let db_pre = dir.path().join("intermediate-pre.sqlite");
    {
        let ledger = Ledger::open(&db_pre).unwrap();
        ledger
            .execute_raw_for_test(&format!(
                "INSERT INTO usage_events VALUES ('{legacy_id}','codex','{scope}','rollout','11111111-2222-3333-4444-555555555555',NULL,{ts_ms},'gpt-6.2-sol','standard',123000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]','{}',1);",
                old_sessions_path.to_string_lossy().replace('\'', "''"),
            ))
            .unwrap();
    }
    let mut cfg_b = AppConfig::default();
    cfg_b.antigravity.enabled = false;
    cfg_b.codex.codex_home = Some(home);
    let mut eng_b = QuotaEngine::new(
        cfg_b,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open(&db_pre).unwrap(),
    )
    .unwrap();
    let (_, vm_b, _, _) = eng_b.refresh_once_at(true, ts_ms + 60_000).unwrap();
    assert_eq!(
        vm_b.providers[1].windows.all_time.total_input_tokens,
        123_000
    );
    assert_eq!(vm_b.providers[1].windows.all_time.requests, 1);
}

#[test]
fn verify_file_anchor_after_scan_rejects_concurrent_prefix_or_segment_mutation() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("rollout.jsonl");

    let seg1 = "{\"a\":1000}\n";
    let seg2 = "{\"b\":2000}\n";
    let seg1_mut = "{\"a\":9000}\n";
    let seg2_mut = "{\"b\":8000}\n";

    fs::write(&p, seg1).unwrap();
    let old_off = seg1.len() as u64;
    let old_anchor = file_anchor_hash(&p, old_off).unwrap();

    // Valid append: seg1 intact + seg2 appended
    fs::write(&p, format!("{seg1}{seg2}")).unwrap();
    let end_off = (seg1.len() + seg2.len()) as u64;
    let seg2_hash = sha256_hex(seg2);
    let ok_verified =
        verify_file_anchor_after_scan(&p, old_off, Some(&old_anchor), end_off, &seg2_hash);
    assert!(ok_verified.is_some());
    assert_eq!(
        ok_verified.unwrap().anchor_hash,
        file_anchor_hash(&p, end_off).unwrap()
    );

    // Concurrent prefix rewrite after pre-check (seg1 -> seg1_mut while seg2 matches) -> MUST reject!
    fs::write(&p, format!("{seg1_mut}{seg2}")).unwrap();
    assert!(
        verify_file_anchor_after_scan(&p, old_off, Some(&old_anchor), end_off, &seg2_hash)
            .is_none(),
        "post-scan anchor check MUST reject when prefix [0..start_offset] mutated concurrently"
    );

    // Concurrent segment mutation during/after scan (seg2 -> seg2_mut) -> MUST reject!
    fs::write(&p, format!("{seg1}{seg2_mut}")).unwrap();
    assert!(
        verify_file_anchor_after_scan(&p, old_off, Some(&old_anchor), end_off, &seg2_hash)
            .is_none(),
        "post-scan anchor check MUST reject when scanned segment [start_offset..end_offset] mutated"
    );
}

#[test]
fn codex_switching_path_spelling_relative_to_absolute_rescan_replaces_old_tokens() {
    let cwd = std::env::current_dir().unwrap();
    let rel_parent = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("test-rel-paths");
    fs::create_dir_all(&rel_parent).unwrap();
    let dir = tempfile::tempdir_in(&rel_parent).unwrap();
    let abs_home = fs::canonicalize(dir.path()).unwrap().join("codex-home");
    let sessions = abs_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    // Compute genuine relative path from `cwd` to `abs_home` without mutating process CWD
    let cwd_canon = fs::canonicalize(&cwd).unwrap();
    let rel_home = {
        let mut cwd_comps = cwd_canon.components().peekable();
        let mut tgt_comps = abs_home.components().peekable();
        while cwd_comps.peek().is_some() && cwd_comps.peek() == tgt_comps.peek() {
            cwd_comps.next();
            tgt_comps.next();
        }
        let mut rel = std::path::PathBuf::new();
        for _ in cwd_comps {
            rel.push("..");
        }
        for c in tgt_comps {
            rel.push(c.as_os_str());
        }
        rel
    };
    assert!(
        rel_home.is_relative(),
        "expected genuine relative codex_home path"
    );

    let rollout = sessions.join("rollout-2026-11-30-11111111-2222-3333-4444-555555555555.jsonl");
    let line_10k = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    let line_20k = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":20000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":20000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    assert_eq!(line_10k.len(), line_20k.len());
    fs::write(&rollout, line_10k).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let now_ms = Utc::now().timestamp_millis();

    // Scan 1 using RELATIVE path -> 10,000 tokens
    let mut prov_rel = CodexProvider::with_home(rel_home);
    assert!(
        prov_rel
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let sum1: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&prov_rel.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(sum1, 10_000);

    // Same-length rewrite: 10,000 -> 20,000
    fs::write(&rollout, line_20k).unwrap();
    File::options()
        .write(true)
        .open(&rollout)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    // Scan 2 using ABSOLUTE path -> same scope, same canonical checkpoint & source_path -> MUST be 20,000, NOT 30,000!
    let mut prov_abs = CodexProvider::with_home(abs_home);
    assert_eq!(prov_rel.scope_key(), prov_abs.scope_key());
    assert!(
        prov_abs
            .collect_incremental(&mut ledger, now_ms + 3_000)
            .unwrap()
            .changed
    );
    let sum2: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&prov_abs.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum2, 20_000,
        "switching Codex path from relative to absolute after same-length rewrite must show 20,000, NOT 30,000"
    );
}

#[test]
fn partially_migrated_mixed_ledger_with_a_in_scope_and_a_quota_in_default_does_not_leak_to_b() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("partially-migrated.sqlite");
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

    let scope_a = CodexProvider::with_home(home_a).scope_key();

    // Seed exact schema from previous build BEFORE `ledger_meta` existed:
    // A's usage ALREADY moved to `scope_a`, while B's usage + A's 72% quota + A's archive remain in `'default'`!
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
                bucket_id TEXT NOT NULL, plan_tier TEXT NOT NULL DEFAULT '',
                cycle_start_ms INTEGER NOT NULL, cycle_end_ms INTEGER NOT NULL,
                max_used_percent REAL NOT NULL, used_input_tokens INTEGER NOT NULL,
                cache_hit_rate_pct REAL NOT NULL, used_cost_usd REAL NOT NULL,
                inferred_full_week_usd REAL, inferred_full_week_input_tokens INTEGER,
                updated_at_ms INTEGER NOT NULL, window_mode TEXT NOT NULL DEFAULT 'fixed',
                PRIMARY KEY (provider, scope_key, bucket_id, plan_tier, cycle_start_ms)
            ) STRICT;
            CREATE TABLE scan_checkpoints (
                key TEXT PRIMARY KEY, provider TEXT NOT NULL, scope_key TEXT NOT NULL DEFAULT 'default',
                file_identity TEXT NOT NULL, mtime_ms INTEGER NOT NULL, byte_offset INTEGER NOT NULL,
                line_number INTEGER NOT NULL, parser_state_json TEXT, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
        // A's event already migrated into `scope_a`
        conn.execute(
            "INSERT INTO usage_events VALUES (?1,'codex',?2,'rollout','sa',NULL,?3,'gpt-6.2-sol','standard',200000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?4,1)",
            rusqlite::params![format!("cdx:{scope_a}:a1"), scope_a, now_ms - 120_000, path_a_del.to_string_lossy().to_string()],
        )
        .unwrap();
        // B's event still in 'default'
        conn.execute(
            "INSERT INTO usage_events VALUES ('cdx:b1','codex','default','rollout','sb',NULL,?1,'gpt-6.2-sol','standard',400000,0,0,500,0,NULL,NULL,NULL,NULL,'[\"codex\"]',?2,1)",
            rusqlite::params![now_ms - 30_000, path_b_live.to_string_lossy().to_string()],
        )
        .unwrap();
        // A's newer 72% quota & archive left behind in 'default'
        conn.execute(
            "INSERT INTO quota_snapshots VALUES ('cdx:qa-leftover','codex','default','codex',NULL,'account','rollout',1,'plus','five_hour',300,72.0,?1,0,?2,NULL)",
            rusqlite::params![reset_5h * 1_000, now_ms - 5_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO weekly_cycle_archive VALUES ('codex','default','codex','plus',?1,?2,40.0,200000,50.0,10.0,25.0,500000,?3,'fixed')",
            rusqlite::params![now_ms - 14 * 86_400_000, now_ms - 7 * 86_400_000, now_ms - 7 * 86_400_000],
        )
        .unwrap();
    }

    // Open B -> MUST show B's 400k & 10% quota, NEVER stealing A's leftover 72% quota or archive!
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
    let (_, vm_b, _, _) = eng_b.refresh_once_at(true, now_ms).unwrap();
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
        "B must display 10%, NEVER A's leftover 72% snapshot from partially-migrated default scope"
    );
    assert!(
        vm_b.providers[1].anti_nerf.history_weeks.is_empty(),
        "B must NOT inherit A's leftover weekly archive"
    );

    let conn = Connection::open(&db_path).unwrap();
    let qa_scope: String = conn
        .query_row(
            "SELECT scope_key FROM quota_snapshots WHERE id = 'cdx:qa-leftover'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(qa_scope, "legacy-ambiguous");
}

#[test]
fn codex_truncation_defers_replacement_while_archived_copy_is_locked_and_recovers_after_unlock() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    let archived = codex_home.join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&archived).unwrap();

    let fname = "rollout-2026-11-30-11111111-2222-3333-4444-999999999999.jsonl";
    let orig_path = sessions.join(fname);
    let arch_path = archived.join(fname);
    let r1 = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
    let r2 = "{\"timestamp\":\"2026-11-30T08:01:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":20000,\"cached_input_tokens\":0,\"output_tokens\":200}}}}\n";
    let r3 = "{\"timestamp\":\"2026-11-30T08:02:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":10000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":30000,\"cached_input_tokens\":0,\"output_tokens\":300}}}}\n";
    let full = format!("{r1}{r2}{r3}");
    fs::write(&orig_path, &full).unwrap();
    fs::write(&arch_path, &full).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(codex_home);
    let now_ms = Utc::now().timestamp_millis();

    // Scan 1: baseline = 30,000
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let sum1: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(sum1, 30_000);

    // Truncate original down to 10,000 while holding an exclusive lock on archived copy!
    fs::write(&orig_path, r1).unwrap();
    File::options()
        .write(true)
        .open(&orig_path)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    #[cfg(windows)]
    let lock_guard = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&arch_path)
            .unwrap()
    };
    #[cfg(unix)]
    let lock_guard = {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&arch_path, fs::Permissions::from_mode(0o000)).unwrap();
        arch_path.clone()
    };

    // Scan 2 while archived copy is locked: MUST defer replacement and keep 30,000!
    let out_locked = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(!out_locked.diagnostics.warnings.is_empty());
    let sum_locked: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum_locked, 30_000,
        "truncating sessions rollout while archived copy is locked must NOT drop usage from 30,000 to 10,000"
    );

    // Release exclusive lock
    #[cfg(windows)]
    drop(lock_guard);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&lock_guard, fs::Permissions::from_mode(0o644)).unwrap();
    }

    // Scan 3 after unlock: MUST rescan both copies and preserve all 30,000!
    let _ = provider
        .collect_incremental(&mut ledger, now_ms + 6_000)
        .unwrap();
    let sum_after: u64 = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum_after, 30_000,
        "after archived copy unlocks, follow-up scan must keep full 30,000 tokens"
    );
}

#[test]
fn codex_full_scan_without_checkpoint_replaces_existing_source_rows() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("codex");
    let rollout = home.join("sessions/rollout.jsonl");
    fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    let db = dir.path().join("ledger.sqlite");
    let write_rollout = |input| {
        let usage = serde_json::json!({"input_tokens": input, "output_tokens": 100});
        let line = serde_json::json!({
            "timestamp": "2026-11-30T08:00:00Z", "type": "event_msg",
            "payload": {"type": "token_count", "model": "gpt-6.2-sol",
                        "info": {"last_token_usage": usage, "total_token_usage": usage}}
        });
        fs::write(&rollout, format!("{line}\n")).unwrap();
    };
    let mut provider = CodexProvider::with_home(home);
    let now = Utc::now().timestamp_millis();
    write_rollout(10_000);
    provider
        .collect_incremental(&mut Ledger::open(&db).unwrap(), now)
        .unwrap();
    Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM scan_checkpoints", [])
        .unwrap();
    write_rollout(20_000);
    let mut ledger = Ledger::open(&db).unwrap();
    provider
        .collect_incremental(&mut ledger, now + 1000)
        .unwrap();

    let events = ledger
        .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].uncached_input_tokens, 20_000);
}
