use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::time::{Duration as StdDuration, SystemTime};

use chrono::{Duration, Utc};
use quota_core::aggregator::build_dashboard;
use quota_core::config::{AppConfig, ModelPriceOverride};
use quota_core::ledger::Ledger;
use quota_core::model::{
    AntiNerfStatus, CapacityConfidence, ProviderId, ServiceTier, UsageEvent, WeeklyCycleRecord,
    WindowKind,
};
use quota_core::pricing::PricingCatalog;
use quota_core::providers::antigravity::{
    configure_agy_statusline, parse_statusline_payload, save_live_quota, AntigravityProvider,
    AntigravityRoot,
};
use quota_core::providers::{
    file_anchor_hash, normalize_prefix_path, sha256_hex, verify_file_anchor_after_scan,
    QuotaProvider,
};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn antigravity_incremental_scan_dedups_chunks_and_captures_tps_across_appends() {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-001");
    let logs = conv.join(".system_generated").join("logs");
    let chunks = logs.join("chunks").join("transcript");
    fs::create_dir_all(&chunks).unwrap();

    let chunk0 = concat!(
        r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-26T05:12:34Z","content":"<USER_REQUEST>\n帮我统计 agy 用量\n</USER_REQUEST>"}"#,
        "\n",
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T05:12:35Z","model":"gemini-4-neon-xhigh","input_tokens":10000,"cache_read_tokens":0,"output_tokens":1000}"#,
        "\n",
        r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-26T05:12:45Z","content":"tool output"}"#,
        "\n"
    );
    let chunk1 = concat!(
        r#"{"step_index":5,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T05:13:00Z","model":"gemini-4-neon-xhigh","input_tokens":5000,"cache_read_tokens":10000,"output_tokens":500}"#,
        "\n"
    );
    fs::write(chunks.join("00000000.jsonl"), chunk0).unwrap();
    fs::write(chunks.join("00000001.jsonl"), chunk1).unwrap();
    // Primary repeats step 5; deduplication must keep exactly 2 records.
    fs::write(logs.join("transcript.jsonl"), chunk1).unwrap();

    let live_file = dir.path().join("agy-live.json");
    let settings_file = dir.path().join("settings.json");

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        live_file,
        settings_file,
    );

    let now_ms = Utc::now().timestamp_millis();
    let out1 = provider.collect_incremental(&mut ledger, now_ms).unwrap();
    assert!(out1.changed);
    let events = ledger
        .load_usage_events(Some(ProviderId::Antigravity), None)
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].uncached_input_tokens, 10_000);
    assert_eq!(events[0].output_duration_ms, Some(10_000.0));
    // P2-8 Privacy: USER_INPUT prompt text MUST NOT be extracted or persisted anywhere.
    assert_eq!(events[0].session_title, None);
    let cp_key = format!(
        "agy:{}:{}",
        provider.scope_key(),
        normalize_prefix_path(&chunks.join("00000000.jsonl"))
    );
    let cp = ledger.get_checkpoint(&cp_key).unwrap().unwrap();
    assert!(
        !cp.parser_state_json
            .as_deref()
            .unwrap_or("")
            .contains("帮我统计"),
        "checkpoint parser_state must never store USER_INPUT prompt snippets"
    );
    assert_eq!(events[1].cache_read_tokens, 10_000);
    assert_eq!(events[1].output_duration_ms, None);

    // Append immediate step 6 GENERIC to transcript.jsonl -> incremental pass must enrich step 5 TPS!
    let appended = format!(
        "{}{}\n",
        chunk1,
        r#"{"step_index":6,"type":"GENERIC","created_at":"2026-11-26T05:13:10Z","content":"done"}"#
    );
    fs::write(logs.join("transcript.jsonl"), appended).unwrap();

    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(out2.changed);
    let events_after = ledger
        .load_usage_events(Some(ProviderId::Antigravity), None)
        .unwrap();
    assert_eq!(events_after.len(), 2);
    assert_eq!(events_after[1].output_duration_ms, Some(10_000.0));
}

#[test]
fn pending_transcript_audit_preserves_partial_lines_and_timing() {
    use std::io::Write;

    let dir = tempdir().unwrap();
    let logs = dir.path().join("conversation/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript.jsonl");
    let pad = format!(
        "{{\"step_index\":0,\"type\":\"GENERIC\",\"content\":\"{}\"}}\n",
        "x".repeat(1024)
    );
    let first = r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T05:12:35Z","model":"gemini-4-neon","input_tokens":1000,"output_tokens":100}"#;
    fs::write(&path, pad.repeat(1024) + first + "\n").unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".into(),
            path: dir.path().to_owned(),
        }],
        dir.path().join("live.json"),
        dir.path().join("settings.json"),
    );
    let mut ledger = Ledger::open_in_memory().unwrap();
    let now = Utc::now().timestamp_millis();
    provider.collect_incremental(&mut ledger, now).unwrap();
    let source = normalize_prefix_path(&path);
    let key = format!("agy:{}:{}", provider.scope_key(), source);
    let changed = [std::path::PathBuf::from(source)];
    File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(br#"{"step_index":2,"type":"GENERIC","#)
        .unwrap();
    provider
        .collect_changed(&mut ledger, now + 5000, &changed)
        .unwrap();
    let pending = ledger.get_checkpoint(&key).unwrap().unwrap();
    assert!(pending.file_identity.starts_with("pending:"));
    provider
        .verify_and_collect(&mut ledger, now + 6000)
        .unwrap();
    let checked = ledger.get_checkpoint(&key).unwrap().unwrap();
    assert!(!checked.file_identity.starts_with("pending:"));
    assert_eq!(pending.byte_offset, checked.byte_offset);
    assert_eq!(pending.parser_state_json, checked.parser_state_json);
    File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"\"created_at\":\"2026-11-26T05:12:45Z\"}\n")
        .unwrap();
    provider
        .collect_changed(&mut ledger, now + 10000, &changed)
        .unwrap();
    let events = ledger.load_usage_events(None, None).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].output_duration_ms, Some(10000.0));
}

#[test]
fn oversized_partial_record_is_skipped_after_its_newline_without_losing_the_next_record() {
    use quota_core::providers::JSONL_HARD_LINE_BYTES;
    use std::io::Write;

    let dir = tempdir().unwrap();
    let logs = dir.path().join("conversation/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript.jsonl");
    File::create(&path)
        .unwrap()
        .set_len(JSONL_HARD_LINE_BYTES as u64 + 32)
        .unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".into(),
            path: dir.path().to_owned(),
        }],
        dir.path().join("live.json"),
        dir.path().join("settings.json"),
    );
    let mut ledger = Ledger::open_in_memory().unwrap();
    let now = Utc::now().timestamp_millis();
    let partial = provider.collect_incremental(&mut ledger, now).unwrap();
    assert_eq!(partial.diagnostics.oversized_lines, 0);
    assert!(partial.events.is_empty());

    let mut append = File::options().append(true).open(&path).unwrap();
    writeln!(
        append,
        "\n{}",
        json!({
            "step_index": 1, "type": "PLANNER_RESPONSE", "created_at": Utc::now().to_rfc3339(),
            "model": "gemini-test", "input_tokens": 100, "output_tokens": 10
        })
    )
    .unwrap();
    drop(append);
    let complete = provider.collect_incremental(&mut ledger, now).unwrap();
    assert_eq!(complete.diagnostics.oversized_lines, 1);
    assert_eq!(complete.events.len(), 1);
    assert_eq!(complete.events[0].source_line, 2);
    assert!(provider
        .collect_incremental(&mut ledger, now)
        .unwrap()
        .events
        .is_empty());
}

#[test]
fn antigravity_pricing_matches_gemini_long_context_and_overrides() {
    let cat = PricingCatalog::builtin_only();
    let ev_normal = UsageEvent {
        id: "1".into(),
        provider: ProviderId::Antigravity,
        source: "cli".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: 1_795_000_000_000,
        model: "gemini-3-1-pro-preview".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 20_000,
        cache_read_tokens: 80_000,
        cache_write_tokens: 0,
        output_tokens: 10_000,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec![],
        source_path: "t.jsonl".into(),
        source_line: 1,
    };
    let normal = cat.calculate_event(&ev_normal);
    assert!(normal.is_priced);
    assert!(!normal.long_context_applied);
    assert!((normal.token_costs.uncached_input_usd - 0.04).abs() < 1e-9);
    assert!((normal.token_costs.cached_input_usd - 0.016).abs() < 1e-9);
    assert!((normal.token_costs.output_usd - 0.12).abs() < 1e-9);
    assert!((normal.cache_savings_usd - 0.144).abs() < 1e-9);

    let mut ev_long = ev_normal.clone();
    ev_long.uncached_input_tokens = 50_000;
    ev_long.cache_read_tokens = 200_000;
    let long = cat.calculate_event(&ev_long);
    assert!(long.long_context_applied);
    assert!((long.token_costs.uncached_input_usd - 0.20).abs() < 1e-9);
    assert!((long.token_costs.cached_input_usd - 0.08).abs() < 1e-9);
    assert!((long.token_costs.output_usd - 0.18).abs() < 1e-9);

    // Override takes precedence
    let mut ov = BTreeMap::new();
    ov.insert(
        "gemini-4-neon".to_string(),
        ModelPriceOverride {
            display_name: Some("Custom Neon".into()),
            input_per_m: 9.0,
            cache_read_per_m: 0.9,
            output_per_m: 30.0,
            ..Default::default()
        },
    );
    let custom_cat = PricingCatalog::load(None, &ov).unwrap();
    let res = custom_cat
        .resolve(
            "gemini-4-neon-xhigh",
            1_795_000_000_000,
            ServiceTier::Standard,
        )
        .unwrap();
    assert_eq!(res.source, "override");
    assert!((res.input_per_m - 9.0).abs() < 1e-9);
}

#[test]
fn antigravity_statusline_alignment_capacity_and_anti_nerf_detection() {
    let dir = tempdir().unwrap();
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let week_reset = now + Duration::days(5);
    let five_h_reset = now + Duration::hours(3);

    // StatusLine payload with active Gemini buckets and idle-full 3P bucket
    let payload = json!({
        "product": "antigravity-cli",
        "plan_tier": "Pro",
        "quota": {
            "gemini-5h": { "remaining_fraction": 0.80, "reset_time": five_h_reset.to_rfc3339() },
            "gemini-weekly": { "remaining_fraction": 0.75, "reset_time": week_reset.to_rfc3339() },
            "3p-5h": { "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z" }
        }
    });
    let live = parse_statusline_payload(&payload, now);
    assert!(live.buckets.get("3p-5h").unwrap().is_idle_full());
    assert_eq!(
        live.buckets.get("gemini-weekly").unwrap().window,
        WindowKind::Weekly
    );

    let live_path = dir.path().join("agy-quota-live.json");
    save_live_quota(&live_path, &live).unwrap();

    // Configure & uninstall settings preserving unrelated keys
    let settings = dir.path().join("settings.json");
    fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();
    configure_agy_statusline(&settings, Some("ai-quota-cli statusline"), true, false).unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(after["theme"], "dark");
    assert_eq!(after["statusLine"]["command"], "ai-quota-cli statusline");

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(vec![], live_path, settings);
    provider.collect_incremental(&mut ledger, now_ms).unwrap();

    // Seed 2 prior weeks averaging $250 full-week equivalent to verify Anti-Nerf tightening detection
    for weeks_ago in [2i64, 1i64] {
        let start = now_ms - weeks_ago * 7 * 86_400_000 - 2 * 86_400_000;
        ledger
            .upsert_weekly_cycle(&WeeklyCycleRecord {
                provider: ProviderId::Antigravity,
                bucket_id: "gemini-weekly".into(),
                cycle_start_ms: start,
                cycle_end_ms: start + 7 * 86_400_000,
                max_used_percent: 50.0,
                used_input_tokens: 50_000_000,
                used_total_tokens: None,
                cache_hit_rate_pct: 80.0,
                used_cost_usd: 125.0,
                inferred_full_week_usd: Some(250.0),
                inferred_full_week_input_tokens: Some(100_000_000),
                inferred_full_week_total_tokens: None,
                updated_at_ms: start + 86_400_000,
                window_mode: "fixed".into(),
                plan_tier: Some("Pro".into()),
                ..Default::default()
            })
            .unwrap();
    }

    // Current cycle used 25% of weekly quota with $40 equivalent -> inferred full week = $160 (-36% vs $250!)
    // Input: 10M uncached ($30) + 10M cache read ($1.5) + 0.566667M output ($8.5) = $40 on gemini-4-neon ($3/$0.15/$15)
    ledger
        .upsert_usage_events(&[UsageEvent {
            id: "agy:cur:1".into(),
            provider: ProviderId::Antigravity,
            source: "cli".into(),
            session_id: "s-cur".into(),
            session_title: Some("Current Week".into()),
            timestamp_ms: now_ms - 3_600_000,
            model: "gemini-4-neon".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 10_000_000,
            cache_read_tokens: 10_000_000,
            cache_write_tokens: 0,
            output_tokens: 566_667,
            reasoning_tokens: 0,
            duration_ms: Some(10_000_000.0),
            output_duration_ms: Some(10_000_000.0),
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec![],
            source_path: "t.jsonl".into(),
            source_line: 1,
        }])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.codex.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();

    let agy = &vm.providers[0];
    assert_eq!(agy.capacity.confidence, CapacityConfidence::Reliable);
    // 20M input at 25% used => 80M inferred full week, 60M remaining
    assert_eq!(
        agy.capacity.inferred_full_week_input_tokens,
        Some(80_000_000)
    );
    assert_eq!(
        agy.capacity.inferred_remaining_input_tokens,
        Some(60_000_000)
    );
    assert_eq!(agy.anti_nerf.status, AntiNerfStatus::Tightening);
    assert!((agy.anti_nerf.inferred_full_week_usd.unwrap() - 160.0).abs() < 0.05);
    assert_eq!(agy.secondary_buckets.len(), 1);
    assert!(agy.secondary_buckets[0].is_idle_full);
}

#[test]
fn antigravity_same_length_rewrite_bad_timestamp_dedup_and_eof_without_newline() {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-edge");
    let logs = conv.join(".system_generated").join("logs");
    let chunks = logs.join("chunks").join("transcript");
    fs::create_dir_all(&chunks).unwrap();

    // P2-3 + P2-8: Chunk 0 has USER_INPUT secret + corrupted timestamp on step 3;
    // Chunk 1 has valid step 3 WITHOUT trailing newline (static EOF valid JSON).
    let chunk0 = concat!(
        r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-26T05:00:00Z","content":"secret prompt must not persist"}"#,
        "\n",
        r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"not-a-timestamp","model":"gemini-4-neon","input_tokens":10000,"output_tokens":500}"#,
        "\n"
    );
    let chunk1_no_nl = r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T05:01:00Z","model":"gemini-4-neon","input_tokens":10000,"output_tokens":500}"#;
    // Partial truncated line at EOF of transcript.jsonl must NOT be consumed until flushed.
    let partial_line = r#"{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T05:02:00Z","model":"gemini-4-neon","input_tokens":7777"#;

    let chunk0_path = chunks.join("00000000.jsonl");
    let chunk1_path = chunks.join("00000001.jsonl");
    let primary_path = logs.join("transcript.jsonl");
    fs::write(&chunk0_path, chunk0).unwrap();
    fs::write(&chunk1_path, chunk1_no_nl).unwrap();
    fs::write(&primary_path, partial_line).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );

    let now_ms = Utc::now().timestamp_millis();
    let out1 = provider.collect_incremental(&mut ledger, now_ms).unwrap();
    assert!(out1.changed);
    let evs1 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(
        evs1.len(),
        1,
        "valid step 3 at EOF without newline must be captured"
    );
    assert_eq!(evs1[0].uncached_input_tokens, 10_000);
    assert_eq!(evs1[0].session_title, None);

    // Complete the truncated JSON in transcript.jsonl -> next scan must capture step 4
    let completed = format!("{partial_line},\"output_tokens\":200}}\n");
    fs::write(&primary_path, &completed).unwrap();
    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 2_000)
        .unwrap();
    assert!(out2.changed);
    let evs2 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(evs2.len(), 2);
    assert_eq!(evs2[1].uncached_input_tokens, 7_777);

    // P2-1: Same-length rewrite with bumped mtime must rescan from offset 0 and update tokens
    let rewritten = chunk1_no_nl.replace("10000", "25000");
    assert_eq!(rewritten.len(), chunk1_no_nl.len());
    fs::write(&chunk1_path, &rewritten).unwrap();
    File::options()
        .write(true)
        .open(&chunk1_path)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let out3 = provider
        .collect_incremental(&mut ledger, now_ms + 5_000)
        .unwrap();
    assert!(out3.changed);
    let evs3 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(evs3.len(), 2);
    assert_eq!(evs3[0].uncached_input_tokens, 25_000);
}

#[test]
fn antigravity_atomic_commit_rolls_back_checkpoint_on_write_failure() {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-atomic");
    let logs = conv.join(".system_generated").join("logs");
    fs::create_dir_all(&logs).unwrap();
    let line = concat!(
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T06:00:00Z","model":"gemini-4-neon","input_tokens":12345,"output_tokens":321}"#,
        "\n"
    );
    let transcript = logs.join("transcript.jsonl");
    fs::write(&transcript, line).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );

    // Inject transient write failure on usage_events
    ledger
        .execute_raw_for_test(
            "CREATE TRIGGER fail_agy_usage BEFORE INSERT ON usage_events BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();

    let now_ms = Utc::now().timestamp_millis();
    assert!(provider.collect_incremental(&mut ledger, now_ms).is_err());

    // Checkpoint MUST NOT have advanced
    let cp_key = format!(
        "agy:{}:{}",
        provider.scope_key(),
        normalize_prefix_path(&transcript)
    );
    assert!(ledger.get_checkpoint(&cp_key).unwrap().is_none());

    // Recover from failure and rescan -> event is recovered completely
    ledger
        .execute_raw_for_test("DROP TRIGGER fail_agy_usage;")
        .unwrap();
    let out = provider
        .collect_incremental(&mut ledger, now_ms + 1_000)
        .unwrap();
    assert!(out.changed);
    let evs = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].uncached_input_tokens, 12_345);
}

#[test]
fn antigravity_inplace_longer_rewrite_replaces_old_tokens() {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-longer");
    let logs = conv.join(".system_generated").join("logs");
    fs::create_dir_all(&logs).unwrap();

    let transcript = logs.join("transcript.jsonl");
    let short_line = concat!(
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T07:00:00Z","model":"gemini-4-neon","input_tokens":1020,"output_tokens":100}"#,
        "\n"
    );
    let longer_line = concat!(
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T07:00:00Z","model":"gemini-4-neon","input_tokens":900000,"output_tokens":100}"#,
        "\n"
    );
    assert!(longer_line.len() > short_line.len());
    fs::write(&transcript, short_line).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );

    let now_ms = Utc::now().timestamp_millis();
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let evs1 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(evs1.len(), 1);
    assert_eq!(evs1[0].uncached_input_tokens, 1_020);

    // Rewrite file in place with LONGER content (1,020 -> 900,000)
    fs::write(&transcript, longer_line).unwrap();
    File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let out2 = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(out2.changed);
    let evs2 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(evs2.len(), 1);
    assert_eq!(
        evs2[0].uncached_input_tokens, 900_000,
        "in-place rewrite making file longer must rescan from 0, not treat as append"
    );
}

#[test]
fn antigravity_large_file_unsampled_middle_rewrite_plus_append_is_rescanned() {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-large-96k");
    let logs = conv.join(".system_generated").join("logs");
    fs::create_dir_all(&logs).unwrap();
    let transcript = logs.join("transcript.jsonl");

    // Build a ~96 KiB file with the target 1,000-token record around byte ~26 KiB
    // (strictly between 16 KiB and 40 KiB, which partial sampling would miss!).
    let pad_line = format!(
        "{{\"step_index\":0,\"type\":\"GENERIC\",\"created_at\":\"2026-11-26T07:00:00Z\",\"content\":\"{}\"}}\n",
        "x".repeat(900)
    );
    let mut prefix = String::new();
    for _ in 0..27 {
        prefix.push_str(&pad_line);
    }
    let rec_1000 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T07:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":1000,\"output_tokens\":100}\n";
    let rec_9000 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T07:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":9000,\"output_tokens\":100}\n";
    let mut suffix = String::new();
    for _ in 0..75 {
        suffix.push_str(&pad_line);
    }
    let v1 = format!("{prefix}{rec_1000}{suffix}");
    assert!(v1.len() > 90_000);
    fs::write(&transcript, &v1).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );

    let now_ms = Utc::now().timestamp_millis();
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let sum1: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(sum1, 1_000);

    // Modify record at ~26 KiB from 1,000 -> 9,000 AND append a new 2,000-token record!
    let rec_2000 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-26T07:02:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":2000,\"output_tokens\":100}\n";
    let v2 = format!("{prefix}{rec_9000}{suffix}{rec_2000}");
    fs::write(&transcript, &v2).unwrap();
    File::options()
        .write(true)
        .open(&transcript)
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
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum2, 11_000,
        "full prefix SHA-256 must detect mid-file rewrite inside >64 KiB file (9,000 + 2,000 = 11,000)"
    );
}

#[test]
fn antigravity_post_scan_anchor_rejects_concurrent_prefix_rewrite() {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-post-anchor");
    let logs = conv.join(".system_generated").join("logs");
    fs::create_dir_all(&logs).unwrap();
    let transcript = logs.join("transcript.jsonl");

    let rec_1000 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":1000,\"output_tokens\":100}\n";
    let rec_9000 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":9000,\"output_tokens\":100}\n";
    let rec_2000 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":2000,\"output_tokens\":100}\n";
    let rec_3000 = "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:02:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":3000,\"output_tokens\":100}\n";

    fs::write(&transcript, rec_1000).unwrap();
    let old_off = rec_1000.len() as u64;
    let old_anchor = file_anchor_hash(&transcript, old_off).unwrap();

    // Simulate concurrent rewrite of rec_1000 -> rec_9000 while incremental parser only saw rec_2000
    fs::write(&transcript, format!("{rec_9000}{rec_2000}{rec_3000}")).unwrap();
    let end_off = (rec_1000.len() + rec_2000.len()) as u64;
    assert!(
        verify_file_anchor_after_scan(
            &transcript,
            old_off,
            Some(&old_anchor),
            end_off,
            &sha256_hex(rec_2000),
        )
        .is_none(),
        "post-scan verification MUST reject concurrent prefix rewrite on Antigravity transcript"
    );

    // Full scan from 0 recovers 9,000 + 2,000 + 3,000 = 14,000
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );
    let now_ms = Utc::now().timestamp_millis();
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let total: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(total, 14_000);
}

#[test]
fn antigravity_switching_path_spelling_relative_to_absolute_truncation_replaces_old_tokens() {
    let cwd = std::env::current_dir().unwrap();
    let rel_parent = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("test-rel-paths");
    fs::create_dir_all(&rel_parent).unwrap();
    let dir = tempfile::tempdir_in(&rel_parent).unwrap();
    let abs_root = fs::canonicalize(dir.path()).unwrap();

    // Build a genuine relative path from `cwd` to `dir.path()` without mutating process CWD!
    let cwd_canon = fs::canonicalize(&cwd).unwrap();
    let rel_root = {
        let mut cwd_comps = cwd_canon.components().peekable();
        let mut tgt_comps = abs_root.components().peekable();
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
        rel_root.is_relative(),
        "expected genuine relative root path"
    );

    let conv = abs_root.join("conv-rel-abs");
    let logs = conv.join(".system_generated").join("logs");
    fs::create_dir_all(&logs).unwrap();
    let transcript = logs.join("transcript.jsonl");

    let s1 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let s2 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let s3 = "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:02:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    fs::write(&transcript, format!("{s1}{s2}{s3}")).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let now_ms = Utc::now().timestamp_millis();

    // Scan 1 via RELATIVE path -> 30,000 tokens
    let mut prov_rel = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: rel_root.clone(),
        }],
        rel_root.join("agy-live.json"),
        rel_root.join("settings.json"),
    );
    assert!(
        prov_rel
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let sum1: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&prov_rel.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(sum1, 30_000);

    // Truncate transcript from 30,000 down to 10,000
    fs::write(&transcript, s1).unwrap();
    File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    // Scan 2 via ABSOLUTE path -> same scope, same canonical checkpoint & source_path -> MUST drop to 10,000!
    let mut prov_abs = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: abs_root.clone(),
        }],
        abs_root.join("agy-live.json"),
        abs_root.join("settings.json"),
    );
    assert_eq!(prov_rel.scope_key(), prov_abs.scope_key());
    assert!(
        prov_abs
            .collect_incremental(&mut ledger, now_ms + 3_000)
            .unwrap()
            .changed
    );
    let sum2: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&prov_abs.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum2, 10_000,
        "switching Antigravity root from relative to absolute path after truncation must show 10,000, NOT 30,000"
    );
}

#[test]
fn legacy_scoped_relative_cursor_migrates_and_replaces_on_truncation() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("agy-old-rel.sqlite");
    let agy_root = dir.path().join("agy-dir");
    let logs = agy_root
        .join("conv-01")
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&logs).unwrap();
    let transcript = logs.join("transcript.jsonl");

    let s1 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let s2 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let s3 = "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:02:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let full_content = format!("{s1}{s2}{s3}");
    fs::write(&transcript, &full_content).unwrap();

    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: agy_root.clone(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );
    let scope = provider.scope_key();
    let rel_src = r".\agy-dir\conv-01\.system_generated\logs\transcript.jsonl";
    let old_cp_key = format!("agy:{scope}:{rel_src}");
    let now_ms = Utc::now().timestamp_millis();

    // Seed an older-version scoped ledger containing relative `source_path` and relative checkpoint
    {
        let ledger = Ledger::open(&db_path).unwrap();
        for step in 1..=3 {
            ledger
                .execute_raw_for_test(&format!(
                    "INSERT INTO usage_events VALUES ('agy:{scope}:conv-01:step:{step}','antigravity','{scope}','cli','conv-01',NULL,{now_ms},'gemini-4-neon','standard',10000,0,0,100,0,NULL,NULL,NULL,NULL,'[]','{rel_src}',{step});"
                ))
                .unwrap();
        }
        ledger
            .execute_raw_for_test(&format!(
                "INSERT INTO scan_checkpoints VALUES ('{old_cp_key}','antigravity','{scope}','{rel_src}:12345',1,{},3,NULL,{now_ms});",
                full_content.len()
            ))
            .unwrap();
    }

    // Truncate transcript from 30,000 down to 10,000 before opening with new build
    fs::write(&transcript, s1).unwrap();
    File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(SystemTime::now() + StdDuration::from_secs(10))
        .unwrap();

    let mut ledger = Ledger::open(&db_path).unwrap();
    let out = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(out.changed);
    let evs = ledger
        .load_usage_events_scoped(Some(ProviderId::Antigravity), Some(&scope), None)
        .unwrap();
    let sum: u64 = evs.iter().map(|e| e.uncached_input_tokens).sum();
    assert_eq!(
        sum, 10_000,
        "migrating legacy scoped relative cursor must drop truncated Antigravity log from 30,000 to 10,000"
    );
    assert!(
        ledger.get_checkpoint(&old_cp_key).unwrap().is_none(),
        "old relative checkpoint key must be migrated, leaving zero duplicate cursors"
    );
    let canon_cp_key = format!("agy:{scope}:{}", normalize_prefix_path(&transcript));
    assert!(ledger.get_checkpoint(&canon_cp_key).unwrap().is_some());
}

#[test]
fn antigravity_rebuild_keeps_copy_of_conversation_in_another_root() {
    let dir = tempdir().unwrap();
    let cli = dir.path().join("cli");
    let app = dir.path().join("app");
    let relative_log = "conversation/.system_generated/logs/transcript.jsonl";
    let live_log = cli.join(relative_log);
    let backup_log = app.join(relative_log);
    let first = json!({"step_index": 1, "type": "PLANNER_RESPONSE", "created_at": "2026-11-30T08:00:00Z", "input_tokens": 10_000});
    let second = json!({"step_index": 2, "type": "PLANNER_RESPONSE", "created_at": "2026-11-30T08:01:00Z", "input_tokens": 20_000});
    for path in [&live_log, &backup_log] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{first}\n{second}\n")).unwrap();
    }
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![
            AntigravityRoot {
                source: "cli".into(),
                path: cli,
            },
            AntigravityRoot {
                source: "app".into(),
                path: app,
            },
        ],
        dir.path().join("live.json"),
        dir.path().join("settings.json"),
    );
    let now = Utc::now().timestamp_millis();
    provider.collect_incremental(&mut ledger, now).unwrap();
    fs::write(&live_log, format!("{first}\n")).unwrap();
    provider
        .collect_incremental(&mut ledger, now + 1000)
        .unwrap();

    let events = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events.iter().map(|e| e.uncached_input_tokens).sum::<u64>(),
        30_000
    );
}

#[test]
fn antigravity_truncation_defers_replacement_while_sibling_chunk_is_locked_and_recovers_after_unlock(
) {
    let dir = tempdir().unwrap();
    let conv = dir.path().join("conv-lock");
    let logs = conv.join(".system_generated").join("logs");
    let chunks = logs.join("chunks").join("transcript");
    fs::create_dir_all(&chunks).unwrap();

    let chunk0 = chunks.join("00000000.jsonl");
    let chunk1 = chunks.join("00000001.jsonl");
    let s1 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let s2 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let s3 = "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:02:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":10000,\"output_tokens\":100}\n";
    let full = format!("{s1}{s2}{s3}");
    fs::write(&chunk0, &full).unwrap();
    fs::write(&chunk1, &full).unwrap();

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            source: "cli".to_string(),
            path: dir.path().to_path_buf(),
        }],
        dir.path().join("agy-live.json"),
        dir.path().join("settings.json"),
    );
    let now_ms = Utc::now().timestamp_millis();

    // Scan 1: baseline = 30,000
    assert!(
        provider
            .collect_incremental(&mut ledger, now_ms)
            .unwrap()
            .changed
    );
    let sum1: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(sum1, 30_000);

    // Truncate chunk0 down to 10,000 while holding an exclusive lock on intact chunk1!
    fs::write(&chunk0, s1).unwrap();
    File::options()
        .write(true)
        .open(&chunk0)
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
            .open(&chunk1)
            .unwrap()
    };
    #[cfg(unix)]
    let lock_guard = {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&chunk1, fs::Permissions::from_mode(0o000)).unwrap();
        chunk1.clone()
    };

    // Scan 2 while chunk1 is unreadable: MUST defer replacement and keep 30,000!
    let out_locked = provider
        .collect_incremental(&mut ledger, now_ms + 3_000)
        .unwrap();
    assert!(!out_locked.diagnostics.warnings.is_empty());
    let sum_locked: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum_locked, 30_000,
        "truncating chunk0 while sibling chunk1 is locked must NOT drop usage from 30,000 to 10,000"
    );

    // Release exclusive lock
    #[cfg(windows)]
    drop(lock_guard);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&lock_guard, fs::Permissions::from_mode(0o644)).unwrap();
    }

    // Scan 3 after unlock: MUST rescan both chunks atomically and preserve all 30,000!
    let _ = provider
        .collect_incremental(&mut ledger, now_ms + 6_000)
        .unwrap();
    let sum_after: u64 = ledger
        .load_usage_events_scoped(
            Some(ProviderId::Antigravity),
            Some(&provider.scope_key()),
            None,
        )
        .unwrap()
        .iter()
        .map(|e| e.uncached_input_tokens)
        .sum();
    assert_eq!(
        sum_after, 30_000,
        "after sibling chunk1 unlocks, follow-up scan must keep full 30,000 tokens"
    );
}

#[test]
fn statusline_setup_preserves_foreign_hooks_and_removes_only_its_own() {
    let dir = tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let foreign =
        r#"{"statusLine":{"type":"command","command":"other-statusline"},"theme":"system"}"#;
    fs::write(&settings, foreign).unwrap();
    let command = r#""C:\Program Files\AI Quota\ai-quota-cli.exe" statusline"#;
    assert!(configure_agy_statusline(&settings, Some(command), true, false).is_err());
    assert!(configure_agy_statusline(&settings, None, true, true).is_err());
    assert_eq!(fs::read_to_string(&settings).unwrap(), foreign);

    fs::write(&settings, r#"{"theme":"system"}"#).unwrap();
    configure_agy_statusline(&settings, Some(command), true, false).unwrap();
    assert!(quota_core::providers::antigravity::is_statusline_configured(&settings));
    configure_agy_statusline(&settings, None, true, true).unwrap();
    let remaining: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    assert_eq!(remaining, serde_json::json!({"theme":"system"}));
}

#[test]
fn agy_percentage_and_window_units_are_explicit_and_raw_quota_is_discarded() {
    let now = Utc::now();
    let payload = json!({"quota": {
        "gemini-rolling-weekly": {
            "remainingPercentage": 1, "resetInSeconds": 1,
            "fixtureOnly": {"text": "synthetic private metadata"}
        },
        "gemini-5h": {"usedPercentage": 99},
        "partner-weekly": {"remaining_percentage": 0},
        "claude-weekly": {"remainingPercentage": 100},
        "gemini-explicit": {"remainingFraction": 1, "windowDurationMins": 10_080},
        "unnamed": {"remainingFraction": 0.99, "resetInSeconds": 1}
    }});
    let live = parse_statusline_payload(&payload, now);
    assert_eq!(
        live.buckets["gemini-rolling-weekly"].window,
        WindowKind::Weekly
    );
    assert_eq!(
        live.buckets["gemini-rolling-weekly"].remaining_fraction,
        Some(0.01)
    );
    assert!((live.buckets["gemini-5h"].remaining_fraction.unwrap() - 0.01).abs() < 1e-12);
    assert_eq!(live.buckets["partner-weekly"].remaining_fraction, Some(0.0));
    assert_eq!(live.buckets["claude-weekly"].remaining_fraction, Some(1.0));
    assert_eq!(live.buckets["gemini-explicit"].window, WindowKind::Weekly);
    assert_eq!(live.buckets["unnamed"].window, WindowKind::Other);
    let mut legacy = serde_json::to_value(live).unwrap();
    legacy["raw_quota"] = payload["quota"].clone();
    let snapshot: quota_core::providers::antigravity::LiveQuotaSnapshot =
        serde_json::from_value(legacy).unwrap();
    let dir = tempdir().unwrap();
    let path = dir.path().join("live.json");
    save_live_quota(&path, &snapshot).unwrap();
    let saved = fs::read_to_string(path).unwrap();
    assert!(!saved.contains("raw_quota"));
    assert!(!saved.contains("fixtureOnly"));
}

#[test]
fn agy_force_recheck_replaces_identical_metadata_transcript() {
    use std::fs::OpenOptions;
    let dir = tempdir().unwrap();
    let logs = dir.path().join("conversation/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript.jsonl");
    let record = |n| {
        format!(
            "{}\n",
            json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "created_at": "2026-11-30T08:00:00Z",
                "model": "gemini-4-neon", "input_tokens": n, "output_tokens": 100
            })
        )
    };
    fs::write(&path, record(10_000)).unwrap();
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = AntigravityProvider::with_roots(
        vec![AntigravityRoot {
            path: dir.path().to_path_buf(),
            source: "cli".into(),
        }],
        dir.path().join("live.json"),
        dir.path().join("settings.json"),
    );
    let now = Utc::now().timestamp_millis();
    assert!(
        provider
            .collect_incremental(&mut ledger, now)
            .unwrap()
            .changed
    );
    fs::write(&path, record(20_000)).unwrap();
    OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert!(
        provider
            .verify_and_collect(&mut ledger, now + 1)
            .unwrap()
            .changed
    );
    let events = ledger
        .load_usage_events(Some(ProviderId::Antigravity), None)
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].uncached_input_tokens, 20_000);
}
