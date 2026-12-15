use chrono::Utc;
use quota_core::aggregator::build_dashboard;
use quota_core::alerts::AlertEngine;
use quota_core::config::{AppConfig, ModelPriceOverride};
use quota_core::forecast::{compute_anti_throttle, compute_quota_forecast, WEEKLY_MS};
use quota_core::ledger::Ledger;
use quota_core::model::{
    AlertKind, AntiNerfStatus, ForecastStatus, FreshnessState, ProviderId, QuotaBucketKind,
    QuotaSnapshot, QuotaSourceKind, ServiceTier, ThrottleStatus, UsageEvent, WeeklyCycleRecord,
    WindowKind,
};
use quota_core::pricing::PricingCatalog;
use quota_core::watcher::QuotaEngine;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use tempfile::tempdir;

mod common;
use common::ts;

#[test]
fn forecast_burn_rate_and_throttle_detection_work_end_to_end() {
    // Deterministic mid-week timestamp (Wednesday) so `now - 24h` stays in the same calendar week
    let now_ms = ts("2026-11-25T15:00:00Z");
    let reset_ms = now_ms + 3 * 3_600_000; // resets in 3h

    // 3 samples over 10m burning 10pp => 60pp/h => remaining 50pp exhausts in 50m (well before 3h reset!)
    let mk_snap = |offset_min: i64, used: f64| QuotaSnapshot {
        id: format!("s-{offset_min}"),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("plus".into()),
        window_kind: WindowKind::FiveHour,
        window_duration_mins: Some(300),
        used_percent: Some(used),
        reset_at_ms: Some(reset_ms),
        disabled: false,
        observed_at_ms: now_ms - offset_min * 60_000,
        source_path: None,
    };
    let snaps = vec![mk_snap(10, 40.0), mk_snap(5, 45.0), mk_snap(0, 50.0)];
    let fc = compute_quota_forecast(&snaps[2], &snaps, now_ms);
    assert_eq!(fc.status, ForecastStatus::Estimated);
    assert!((fc.percentage_points_per_hour.unwrap() - 60.0).abs() < 0.5);

    // Anti-throttle detection: 7 historical fast requests (~100 t/s) followed by 3 slow requests (~35 t/s)
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut events = Vec::new();
    for i in 0..7 {
        events.push(UsageEvent {
            id: format!("fast-{i}"),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "s1".into(),
            session_title: None,
            timestamp_ms: now_ms - (24 - i) * 3_600_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 10_000,
            cache_read_tokens: 40_000,
            cache_write_tokens: 0,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            duration_ms: Some(10_000.0),
            output_duration_ms: Some(10_000.0), // 100 t/s
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "r.jsonl".into(),
            source_line: i as u64 + 1,
        });
    }
    for i in 0..3 {
        events.push(UsageEvent {
            id: format!("slow-{i}"),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "s1".into(),
            session_title: None,
            timestamp_ms: now_ms - (3 - i) * 60_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 10_000,
            cache_read_tokens: 40_000,
            cache_write_tokens: 0,
            output_tokens: 350,
            reasoning_tokens: 0,
            duration_ms: Some(10_000.0),
            output_duration_ms: Some(10_000.0), // 35 t/s
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "r.jsonl".into(),
            source_line: 100 + i as u64,
        });
    }
    ledger.upsert_usage_events(&events).unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(cdx.anti_throttle.status, ThrottleStatus::Throttled);
    assert_eq!(cdx.anti_throttle.recent_sparkline.len(), 10);
}

#[test]
fn codex_weekly_only_plan_does_not_reuse_previous_five_hour_quota() {
    let now = ts("2026-12-14T07:05:00Z");
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let weekly = |id: &str, plan: &str, at: i64| QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: false,
        plan_tier: Some(plan.into()),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(0.0),
        reset_at_ms: Some(at + WEEKLY_MS),
        disabled: false,
        observed_at_ms: at,
        source_path: None,
    };
    let five_hour = |id: &str, at: i64, used: f64| QuotaSnapshot {
        window_kind: WindowKind::FiveHour,
        window_duration_mins: Some(300),
        used_percent: Some(used),
        reset_at_ms: Some(at + 3_600_000),
        ..weekly(id, "plus", at)
    };
    // Leave the old Plus limit live and nearly depleted so a stale selection
    // would also change the pill and fire a spurious alert.
    ledger
        .upsert_quota_snapshots(&[
            five_hour("old-plus", now - 60_000, 99.0),
            weekly("pro-week", "prolite", now),
            QuotaSnapshot {
                plan_tier: Some("prolite".into()),
                used_percent: None,
                ..five_hour("empty-five", now + 30_000, 0.0)
            },
            weekly("back-to-plus", "plus", now + 60_000),
            five_hour("new-plus", now + 120_000, 20.0),
        ])
        .unwrap();
    let mut project =
        |at| build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, at).unwrap();
    let (vm, pill) = project(now);
    let codex = &vm.providers[1];
    assert_eq!(codex.plan_tier.as_deref(), Some("prolite"));
    assert!(codex.weekly_quota_only);
    assert!(codex.five_hour_quota.is_none());
    assert!(codex.secondary_buckets.is_empty());
    assert!(!codex.windows.five_hour_is_quota_aligned);
    assert_eq!(codex.freshness, FreshnessState::Live);
    assert_eq!(pill.providers[0].window_label, "周");
    assert_eq!(pill.providers[0].remaining_percent, Some(100.0));
    assert!(!pill.tooltip_text.contains("5h"));
    assert!(AlertEngine::default().evaluate(&vm, &cfg.alerts).is_empty());

    let (partial, _) = project(now + 30_000);
    assert!(partial.providers[1].weekly_quota_only);
    assert!(partial.providers[1].five_hour_quota.is_none());

    let (waiting, _) = project(now + 60_000);
    assert!(!waiting.providers[1].weekly_quota_only);
    assert!(waiting.providers[1].five_hour_quota.is_none());
    assert!(waiting.providers[1].secondary_buckets.is_empty());
    let (restored, _) = project(now + 120_000);
    let card = restored.providers[1].five_hour_quota.as_ref().unwrap();
    assert_eq!(card.remaining_percent, Some(80.0));
}

#[test]
fn plan_switch_from_fixed_to_rolling_weekly_uses_rolling_window() {
    let now_ms = Utc::now().timestamp_millis();
    let old_fixed_reset = now_ms + 3 * 86_400_000;
    let mk_wk = |id: &str, plan: &str, obs: i64, reset: i64, used: f64| QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some(plan.into()),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(used),
        reset_at_ms: Some(reset),
        disabled: false,
        observed_at_ms: obs,
        source_path: None,
    };

    // Old "plus" plan had strong fixed-window evidence (same reset over 2h span),
    // then user switched to "pro" plan with rolling weekly resets (obs + 7d).
    let snaps = vec![
        mk_wk("p1", "plus", now_ms - 48 * 3_600_000, old_fixed_reset, 20.0),
        mk_wk("p2", "plus", now_ms - 46 * 3_600_000, old_fixed_reset, 25.0),
        mk_wk(
            "r1",
            "pro",
            now_ms - 2 * 3_600_000,
            now_ms - 2 * 3_600_000 + WEEKLY_MS,
            5.0,
        ),
        mk_wk(
            "r2",
            "pro",
            now_ms - 3_600_000,
            now_ms - 3_600_000 + WEEKLY_MS,
            8.0,
        ),
        mk_wk(
            "r3",
            "pro",
            now_ms - 60_000,
            now_ms - 60_000 + WEEKLY_MS,
            10.0,
        ),
    ];

    let mk_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 50_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 1_000,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };

    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger.upsert_quota_snapshots(&snaps).unwrap();
    ledger
        .upsert_usage_events(&[
            mk_ev("old-plus-ev", now_ms - 47 * 3_600_000),
            mk_ev("new-pro-ev", now_ms - 90 * 60_000),
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(cdx.weekly_quota.as_ref().unwrap().window_mode, "rolling");
    assert_eq!(
        cdx.windows.this_week.requests, 1,
        "rolling pro window must include the pro request and exclude old plus request"
    );
    assert!(cdx.windows.this_week_start_ms <= now_ms - 90 * 60_000);
}

#[test]
fn rolling_week_archive_dedup_and_snapshot_aligned_capacity_anti_nerf() {
    let now_ms = Utc::now().timestamp_millis();
    let snap_t1 = now_ms - 3 * 3_600_000;
    let snap_t2 = now_ms - 2 * 3_600_000; // 2-hour-old 10% snapshot

    let snaps = vec![
        QuotaSnapshot {
            id: "rw-1".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("pro".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(5.0),
            reset_at_ms: Some(snap_t1 + WEEKLY_MS),
            disabled: false,
            observed_at_ms: snap_t1,
            source_path: None,
        },
        QuotaSnapshot {
            id: "rw-2".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("pro".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(10.0),
            reset_at_ms: Some(snap_t2 + WEEKLY_MS),
            disabled: false,
            observed_at_ms: snap_t2,
            source_path: None,
        },
    ];

    let mk_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 100_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };

    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger.upsert_quota_snapshots(&snaps).unwrap();
    // 100k input BEFORE the 2h-old 10% snapshot + 100k input AFTER the snapshot
    ledger
        .upsert_usage_events(&[
            mk_ev("before-snap", snap_t2 - 30 * 60_000),
            mk_ev("after-snap", now_ms - 30 * 60_000),
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();

    // Refresh 3 times across moving now_ms within the SAME rolling week
    let mut last_vm = None;
    for step in 0..3 {
        let (vm, _) = build_dashboard(
            &mut ledger,
            &pricing,
            &cfg,
            &HashMap::new(),
            step + 1,
            now_ms + (step as i64) * 10 * 60_000,
        )
        .unwrap();
        last_vm = Some(vm);
    }

    let archived = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(
        archived.len(),
        1,
        "3 refreshes within the same rolling week must update 1 archive row, not write 3"
    );
    assert_eq!(archived[0].used_input_tokens, 100_000);
    assert_eq!(archived[0].inferred_full_week_input_tokens, Some(1_000_000));

    let cdx = &last_vm.unwrap().providers[1];
    assert_eq!(cdx.anti_nerf.baseline_4w_usd, None);
    assert_eq!(cdx.anti_nerf.status, AntiNerfStatus::Insufficient);
    assert_eq!(cdx.capacity.used_input_tokens, 200_000);
    assert_eq!(
        cdx.capacity.inferred_full_week_input_tokens,
        Some(1_000_000),
        "must divide ONLY pre-snapshot 100k by 10%, never post-snapshot 200k"
    );
    assert_eq!(cdx.capacity.inferred_remaining_input_tokens, Some(800_000));
}

#[test]
fn watcher_idle_refresh_transitions_live_to_stale_and_expired_without_new_logs() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    let t0 = ts("2026-11-29T10:00:00Z");
    let reset_5h_secs = (t0 + 10 * 60_000) / 1_000; // resets at t0 + 10m
    let rollout = sessions.join("rollout-2026-11-29-11111111-2222-3333-4444-555555555555.jsonl");
    let content = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"2026-11-29T10:00:00Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":500}},"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":500}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","primary":{{"used_percent":35,"window_minutes":300,"resets_at":{reset_5h_secs}}}}}}}}}"#
        )
    );
    fs::write(&rollout, content).unwrap();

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

    // T0 + 1m -> Live
    let (ch1, vm1, _, _) = engine.refresh_once_at(false, t0 + 60_000).unwrap();
    assert!(ch1);
    assert_eq!(
        vm1.providers[1].five_hour_quota.as_ref().unwrap().freshness,
        FreshnessState::Live
    );

    // T0 + 2m (no new logs, no time boundary crossed) -> unchanged cached view
    let (ch2, _, _, _) = engine.refresh_once_at(false, t0 + 2 * 60_000).unwrap();
    assert!(!ch2);

    // T0 + 6m (zero new logs, crossed 5m staleness boundary) -> MUST rebuild to Stale
    let (ch3, vm3, _, _) = engine.refresh_once_at(false, t0 + 6 * 60_000).unwrap();
    assert!(ch3);
    assert_eq!(vm3.generated_at_ms, t0 + 6 * 60_000);
    assert_eq!(
        vm3.providers[1].five_hour_quota.as_ref().unwrap().freshness,
        FreshnessState::Stale
    );

    // T0 + 11m (zero new logs, crossed reset boundary) -> MUST rebuild to Expired
    let (ch4, vm4, pill4, _) = engine.refresh_once_at(false, t0 + 11 * 60_000).unwrap();
    assert!(ch4);
    assert_eq!(vm4.generated_at_ms, t0 + 11 * 60_000);
    assert_eq!(
        vm4.providers[1].five_hour_quota.as_ref().unwrap().freshness,
        FreshnessState::Expired
    );
    assert_eq!(pill4.providers[0].remaining_percent, None);
    assert_eq!(pill4.providers[0].reset_at_ms, None);
}

#[test]
fn forecast_clears_last_estimate_on_drop_and_supports_rolling_weekly_samples() {
    let now_ms = Utc::now().timestamp_millis();
    let fixed_reset = now_ms + 3 * 3_600_000;

    // P2-5 Part A: Same reset boundary with 30% -> 40% -> 50% followed by drop to 10% MUST clear last_estimate
    let mk_fixed = |offset_min: i64, used: f64| QuotaSnapshot {
        id: format!("drop-{offset_min}"),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("plus".into()),
        window_kind: WindowKind::FiveHour,
        window_duration_mins: Some(300),
        used_percent: Some(used),
        reset_at_ms: Some(fixed_reset),
        disabled: false,
        observed_at_ms: now_ms - offset_min * 60_000,
        source_path: None,
    };
    let dropped_series = vec![
        mk_fixed(20, 30.0),
        mk_fixed(15, 40.0),
        mk_fixed(10, 50.0),
        mk_fixed(0, 10.0),
    ];
    let fc_drop = compute_quota_forecast(&dropped_series[3], &dropped_series, now_ms);
    assert_eq!(fc_drop.status, ForecastStatus::InsufficientData);
    assert!(
        fc_drop.last_estimate.is_none(),
        "used_percent drop (50% -> 10%) must clear prior last_estimate"
    );

    // P2-5 Part B: Rolling weekly with 3 snapshots 6 min apart whose reset shifts forward by +6m each
    let mk_rolling = |offset_min: i64, used: f64| {
        let obs = now_ms - offset_min * 60_000;
        QuotaSnapshot {
            id: format!("roll-{offset_min}"),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("pro".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(used),
            reset_at_ms: Some(obs + WEEKLY_MS),
            disabled: false,
            observed_at_ms: obs,
            source_path: None,
        }
    };
    let rolling_series = vec![
        mk_rolling(12, 20.0),
        mk_rolling(6, 25.0),
        mk_rolling(0, 30.0),
    ];
    let fc_roll = compute_quota_forecast(&rolling_series[2], &rolling_series, now_ms);
    assert_eq!(fc_roll.sample_count, 3);
    assert_eq!(fc_roll.status, ForecastStatus::Estimated);
}

#[test]
fn anti_throttle_excludes_tail_blocks_stale_alerts_and_supports_over_10_consecutive() {
    let now_ms = Utc::now().timestamp_millis();
    let mk_tps_ev = |id: &str, ts_ms: i64, output_tokens: u64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 10_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens,
        reasoning_tokens: 0,
        duration_ms: Some(10_000.0),
        output_duration_ms: Some(10_000.0),
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };

    // P2-6 Part A: 3 fast (100 t/s) then 3 slow (20 t/s) -> tail excluded from baseline (~100 t/s) -> Throttled
    let mut events_a = Vec::new();
    for i in 0..3 {
        events_a.push(mk_tps_ev(
            &format!("f-{i}"),
            now_ms - (10 - i) * 60_000,
            1_000, // 100 t/s
        ));
    }
    for i in 0..3 {
        events_a.push(mk_tps_ev(
            &format!("s-{i}"),
            now_ms - (3 - i) * 60_000,
            200, // 20 t/s
        ));
    }
    let refs_a: Vec<&UsageEvent> = events_a.iter().collect();
    let thr_a = compute_anti_throttle(
        ProviderId::Codex,
        "gpt-6.2-sol",
        ServiceTier::Standard,
        &refs_a,
        &refs_a,
        now_ms,
        50.0,
        3,
    );
    assert!((thr_a.baseline_7d_tps.unwrap() - 100.0).abs() < 1e-6);
    assert_eq!(thr_a.status, ThrottleStatus::Throttled);
    assert!(!thr_a.last_tps_is_stale);

    // P2-6 Part B: Stale throttled sample (>5m old) MUST NOT fire SuspectedThrottle alert
    let mut ledger = Ledger::open_in_memory().unwrap();
    let stale_events: Vec<UsageEvent> = events_a
        .iter()
        .map(|e| {
            let mut copy = e.clone();
            copy.timestamp_ms -= 10 * 60_000;
            copy
        })
        .collect();
    ledger.upsert_usage_events(&stale_events).unwrap();
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm_stale, _) =
        build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    assert_eq!(
        vm_stale.providers[1].anti_throttle.status,
        ThrottleStatus::Throttled
    );
    assert!(vm_stale.providers[1].anti_throttle.last_tps_is_stale);
    let mut alert_engine = AlertEngine::default();
    let alerts = alert_engine.evaluate(&vm_stale, &cfg.alerts);
    assert!(
        !alerts
            .iter()
            .any(|a| a.kind == AlertKind::SuspectedThrottle),
        "stale TPS samples must NEVER fire SuspectedThrottle alert"
    );

    // P2-6 Part C: consecutive_samples > 10 (e.g. 12) must still reach Throttled on full series
    let mut events_c = Vec::new();
    for i in 0..5 {
        events_c.push(mk_tps_ev(
            &format!("fc-{i}"),
            now_ms - (30 - i) * 60_000,
            1_000, // 100 t/s
        ));
    }
    for i in 0..12 {
        events_c.push(mk_tps_ev(
            &format!("sc-{i}"),
            now_ms - (12 - i) * 60_000,
            200, // 20 t/s
        ));
    }
    let refs_c: Vec<&UsageEvent> = events_c.iter().collect();
    let thr_c = compute_anti_throttle(
        ProviderId::Codex,
        "gpt-6.2-sol",
        ServiceTier::Standard,
        &refs_c,
        &refs_c,
        now_ms,
        50.0,
        12,
    );
    assert_eq!(thr_c.recent_sparkline.len(), 10);
    assert_eq!(thr_c.status, ThrottleStatus::Throttled);
}

#[test]
fn rolling_week_archive_survives_14d_prune_and_aligns_snapshot_window_start() {
    let now_ms = Utc::now().timestamp_millis();

    // P1-5 Part A: Rolling epoch older than 14-day retention boundary — earliest retained snapshot
    // shifts forward on every prune + refresh, yet archive MUST stay at 1 row!
    let mk_roll = |id: &str, obs: i64, used: f64| QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("pro".into()),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(used),
        reset_at_ms: Some(obs + WEEKLY_MS),
        disabled: false,
        observed_at_ms: obs,
        source_path: None,
    };
    let mut ledger_a = Ledger::open_in_memory().unwrap();
    let retention_base = now_ms - 14 * 86_400_000;
    ledger_a
        .upsert_quota_snapshots(&[
            mk_roll("old-1", retention_base + 5 * 60_000, 10.0),
            mk_roll("old-2", retention_base + 15 * 60_000, 12.0),
            mk_roll("old-3", retention_base + 25 * 60_000, 15.0),
            mk_roll("old-4", retention_base + 35 * 60_000, 18.0),
            mk_roll("cur-1", now_ms - 2 * 3_600_000, 20.0),
            mk_roll("cur-2", now_ms - 3_600_000, 25.0),
        ])
        .unwrap();
    ledger_a
        .upsert_usage_events(&[UsageEvent {
            id: "ev-a".into(),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "s1".into(),
            session_title: None,
            timestamp_ms: now_ms - 2 * 3_600_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 100_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            duration_ms: None,
            output_duration_ms: None,
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "r.jsonl".into(),
            source_line: 1,
        }])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    for step in 0..4 {
        let t = now_ms + (step as i64) * 10 * 60_000;
        ledger_a.prune(t, 90, 14).unwrap();
        let _ =
            build_dashboard(&mut ledger_a, &pricing, &cfg, &HashMap::new(), step + 1, t).unwrap();
    }
    let archived = ledger_a
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(
        archived.len(),
        1,
        "4 refreshes across 14d retention pruning must stay anchored on 1 archive row"
    );

    // P1-5 Part B: 1-hour-old 50% rolling snapshot covering 200k input (100k at now-7d-30m + 100k at obs-1h)
    // MUST infer 400k full-week input (aligning BOTH window start and end to obs)!
    let mut ledger_b = Ledger::open_in_memory().unwrap();
    let obs = now_ms - 3_600_000;
    ledger_b
        .upsert_quota_snapshots(&[
            mk_roll("b-1", obs - 3_600_000, 25.0),
            mk_roll("b-2", obs, 50.0),
        ])
        .unwrap();
    let mk_b_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 100_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };
    ledger_b
        .upsert_usage_events(&[
            // Inside [obs - 7d, obs], but BEFORE [now - 7d, now]!
            mk_b_ev("front-edge", now_ms - WEEKLY_MS - 30 * 60_000),
            mk_b_ev("recent", obs - 3_600_000),
        ])
        .unwrap();

    let (vm_b, _) =
        build_dashboard(&mut ledger_b, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    assert_eq!(
        vm_b.providers[1].capacity.inferred_full_week_input_tokens,
        Some(400_000),
        "snapshot-aligned rolling inference must include [obs-7d, now-7d) front segment"
    );
}

#[test]
fn anti_throttle_recovered_latest_sample_ignores_hour_old_slow_samples() {
    let now_ms = Utc::now().timestamp_millis();
    let mk_ev = |id: &str, ts_ms: i64, out_toks: u64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 10_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: out_toks,
        reasoning_tokens: 0,
        duration_ms: Some(10_000.0),
        output_duration_ms: Some(10_000.0),
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };

    // Baseline 100 TPS, then TWO 1-hour-old 10 TPS samples + ONE fresh 100 TPS recovered sample
    let events = vec![
        mk_ev("b1", now_ms - 5 * 3_600_000, 1_000),     // 100 t/s
        mk_ev("b2", now_ms - 4 * 3_600_000, 1_000),     // 100 t/s
        mk_ev("b3", now_ms - 3 * 3_600_000, 1_000),     // 100 t/s
        mk_ev("old-slow-1", now_ms - 61 * 60_000, 100), // 10 t/s (1h old)
        mk_ev("old-slow-2", now_ms - 60 * 60_000, 100), // 10 t/s (1h old)
        mk_ev("fresh-ok", now_ms - 10_000, 1_000),      // 100 t/s (recovered!)
    ];

    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger.upsert_usage_events(&events).unwrap();
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();

    assert_eq!(
        vm.providers[1].anti_throttle.status,
        ThrottleStatus::Normal,
        "recovered 100 TPS latest sample must NOT be marked Throttled by hour-old 10 TPS samples"
    );
    let mut alert_engine = AlertEngine::default();
    let alerts = alert_engine.evaluate(&vm, &cfg.alerts);
    assert!(
        !alerts
            .iter()
            .any(|a| a.kind == AlertKind::SuspectedThrottle),
        "recovered speed must emit 0 SuspectedThrottle alerts"
    );

    // Even if latest sample is slow (10 t/s), a 60m gap after the 2 old slow samples is NOT contiguous throttling
    let mut events_gap = events;
    events_gap.last_mut().unwrap().output_tokens = 100; // 10 t/s after 60m gap
    let refs_gap: Vec<&UsageEvent> = events_gap.iter().collect();
    let thr_gap = compute_anti_throttle(
        ProviderId::Codex,
        "gpt-6.2-sol",
        ServiceTier::Standard,
        &refs_gap,
        &refs_gap,
        now_ms,
        50.0,
        3,
    );
    assert_eq!(
        thr_gap.status,
        ThrottleStatus::Slow,
        "hour-old slow samples across a 60m gap must not combine with 1 recent slow sample into Throttled"
    );
}

#[test]
fn sparse_rolling_snapshots_after_14d_prune_stay_rolling_without_duplicate_archive() {
    let now_ms = Utc::now().timestamp_millis();
    let obs_old = now_ms - 14 * 86_400_000 + 5 * 60_000; // pruned after +10m!
    let obs_cur = now_ms - 3_600_000; // 1h ago, 50% used

    let mk_roll = |id: &str, obs: i64, used: f64| QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("pro".into()),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(used),
        reset_at_ms: Some(obs + WEEKLY_MS),
        disabled: false,
        observed_at_ms: obs,
        source_path: None,
    };

    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger
        .upsert_quota_snapshots(&[
            mk_roll("sparse-1", obs_old, 25.0),
            mk_roll("sparse-2", obs_cur, 50.0),
        ])
        .unwrap();
    let mk_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 100_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };
    ledger
        .upsert_usage_events(&[
            mk_ev("front-100k", now_ms - WEEKLY_MS - 30 * 60_000),
            mk_ev("recent-100k", obs_cur - 3_600_000),
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();

    // Refresh 1 (2 snapshots present -> rolling, 1 archive row, 400k inferred)
    let (vm1, _) =
        build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    assert_eq!(
        vm1.providers[1].weekly_quota.as_ref().unwrap().window_mode,
        "rolling"
    );
    assert_eq!(
        vm1.providers[1].capacity.inferred_full_week_input_tokens,
        Some(400_000)
    );
    assert_eq!(
        ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap()
            .len(),
        1
    );

    // Prune at now + 10m -> deletes sparse-1 so ONLY 1 snapshot remains!
    let t2 = now_ms + 10 * 60_000;
    ledger.prune(t2, 90, 14).unwrap();
    assert_eq!(
        ledger
            .load_quota_snapshots(Some(ProviderId::Codex), None)
            .unwrap()
            .len(),
        1
    );

    // Refresh 2 with zero new snapshots/usage -> MUST remain rolling, 1 archive row, 400k inferred!
    let (vm2, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 2, t2).unwrap();
    assert_eq!(
        vm2.providers[1].weekly_quota.as_ref().unwrap().window_mode,
        "rolling",
        "sparse 1-snapshot rolling epoch after 14d prune must keep persisted rolling mode"
    );
    assert_eq!(
        vm2.providers[1].capacity.inferred_full_week_input_tokens,
        Some(400_000),
        "capacity inference must stay 400k, never drop to 200k"
    );
    assert_eq!(
        ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap()
            .len(),
        1,
        "must NOT spawn a duplicate archive row when earliest sparse snapshot is pruned"
    );
}

#[test]
fn plan_switch_from_rolling_to_new_fixed_plan_does_not_inherit_rolling_hint() {
    let now_ms = Utc::now().timestamp_millis();
    let fixed_start = now_ms - 3 * 60_000; // Fixed week started 3m ago
    let first_snap_obs = fixed_start + 2 * 60_000; // First snapshot arrived 2m after fixed start!
    let fixed_reset = fixed_start + WEEKLY_MS; // reset - obs = 7d - 2m (within ±5m!)

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Persisted rolling weekly archive from the OLD `pro` plan
    ledger
        .upsert_weekly_cycle(&quota_core::model::WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: now_ms - 5 * 86_400_000,
            cycle_end_ms: now_ms + 2 * 86_400_000,
            max_used_percent: 30.0,
            used_input_tokens: 300_000,
            used_total_tokens: None,
            cache_hit_rate_pct: 50.0,
            used_cost_usd: 10.0,
            inferred_full_week_usd: Some(33.3),
            inferred_full_week_input_tokens: Some(1_000_000),
            inferred_full_week_total_tokens: None,
            updated_at_ms: now_ms - 3_600_000,
            window_mode: "rolling".into(),
            plan_tier: Some("pro".into()),
            ..Default::default()
        })
        .unwrap();

    // New `plus` fixed plan: 100k tokens occurred at fixed_start + 1m (1m BEFORE first snapshot!)
    ledger
        .upsert_usage_events(&[UsageEvent {
            id: "plus-ev-1".into(),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "s1".into(),
            session_title: None,
            timestamp_ms: fixed_start + 60_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 100_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 1_000,
            reasoning_tokens: 0,
            duration_ms: None,
            output_duration_ms: None,
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "r.jsonl".into(),
            source_line: 1,
        }])
        .unwrap();
    // Single snapshot for new `plus` plan (2m after fixed week start)
    ledger
        .upsert_quota_snapshots(&[QuotaSnapshot {
            id: "plus-snap-1".into(),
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
            reset_at_ms: Some(fixed_reset),
            disabled: false,
            observed_at_ms: first_snap_obs,
            source_path: None,
        }])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(
        cdx.weekly_quota.as_ref().unwrap().window_mode,
        "fixed",
        "new plus plan must NEVER inherit old pro plan's rolling archive hint"
    );
    assert_eq!(
        cdx.windows.this_week.total_input_tokens, 100_000,
        "fixed window must include 100k tokens that happened 1m before the first snapshot"
    );
}

#[test]
fn plan_switch_pro_to_plus_preserves_pro_archive_and_does_not_cross_compare_anti_nerf() {
    let now_ms = ts("2026-11-25T15:00:00Z");
    let pro_cycle_start = now_ms - 6 * 86_400_000; // Pro rolling cycle start
    let plus_fixed_start = pro_cycle_start + 60_000; // Plus fixed cycle starts ONLY 1 minute after Pro!
    let plus_fixed_reset = plus_fixed_start + WEEKLY_MS;
    let plus_snap_obs = now_ms - 60_000;

    let mut ledger = Ledger::open_in_memory().unwrap();
    // 1. Historical Pro cycle from 2 weeks ago ($100 full-week inferred) + Active Pro cycle 1m before Plus (80% high-water)
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: now_ms - 20 * 86_400_000,
            cycle_end_ms: now_ms - 13 * 86_400_000,
            max_used_percent: 80.0,
            used_input_tokens: 40_000_000,
            used_total_tokens: None,
            cache_hit_rate_pct: 50.0,
            used_cost_usd: 80.0,
            inferred_full_week_usd: Some(100.0),
            inferred_full_week_input_tokens: Some(50_000_000),
            inferred_full_week_total_tokens: None,
            updated_at_ms: now_ms - 13 * 86_400_000,
            window_mode: "rolling".into(),
            plan_tier: Some("pro".into()),
            ..Default::default()
        })
        .unwrap();
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: pro_cycle_start,
            cycle_end_ms: pro_cycle_start + WEEKLY_MS,
            max_used_percent: 80.0,
            used_input_tokens: 40_000_000,
            used_total_tokens: None,
            cache_hit_rate_pct: 50.0,
            used_cost_usd: 80.0,
            inferred_full_week_usd: Some(100.0),
            inferred_full_week_input_tokens: Some(50_000_000),
            inferred_full_week_total_tokens: None,
            updated_at_ms: now_ms - 3_600_000,
            window_mode: "rolling".into(),
            plan_tier: Some("pro".into()),
            ..Default::default()
        })
        .unwrap();

    // 2. User switches to Plus fixed week: ~$0.205 usage at 20% used => ~$1.025 inferred full-week!
    // gpt-6.2-sol standard: $2/1M input + $10/1M output => 100k input ($0.20) + 500 output ($0.005) = $0.205
    ledger
        .upsert_usage_events(&[UsageEvent {
            id: "plus-ev-1".into(),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "s-plus".into(),
            session_title: None,
            timestamp_ms: plus_snap_obs - 60_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 100_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 500,
            reasoning_tokens: 0,
            duration_ms: None,
            output_duration_ms: None,
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "r-plus.jsonl".into(),
            source_line: 1,
        }])
        .unwrap();
    ledger
        .upsert_quota_snapshots(&[QuotaSnapshot {
            id: "plus-wk-1".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("plus".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(20.0),
            reset_at_ms: Some(plus_fixed_reset),
            disabled: false,
            observed_at_ms: plus_snap_obs,
            source_path: None,
        }])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];

    // P1-4: Plus must write its OWN archive row at 20% WITHOUT overwriting Pro's 80% row 1 minute away!
    assert_eq!(cdx.weekly_quota.as_ref().unwrap().used_percent, Some(20.0));
    assert_eq!(cdx.weekly_quota.as_ref().unwrap().window_mode, "fixed");

    let all_cycles = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    let pro_cur = all_cycles
        .iter()
        .find(|c| c.plan_tier.as_deref() == Some("pro") && c.cycle_start_ms == pro_cycle_start)
        .expect("Pro rolling archive row must remain completely intact");
    assert_eq!(pro_cur.window_mode, "rolling");
    assert!((pro_cur.max_used_percent - 80.0).abs() < 1e-9);
    assert_eq!(pro_cur.inferred_full_week_usd, Some(100.0));

    let plus_cur = all_cycles
        .iter()
        .find(|c| c.plan_tier.as_deref() == Some("plus"))
        .expect("Plus must get its own distinct archive row");
    assert_eq!(plus_cur.window_mode, "fixed");
    assert_eq!(plus_cur.cycle_start_ms, plus_fixed_start);
    assert!((plus_cur.max_used_percent - 20.0).abs() < 1e-9);
    assert!((plus_cur.inferred_full_week_usd.unwrap() - 1.025).abs() < 0.01);

    let history = &cdx.anti_nerf.history_weeks;
    assert_eq!(history.len(), 3);
    assert!(history[..2].iter().all(|point| {
        point.plan_tier.as_deref() == Some("pro") && !point.is_current_plan && !point.is_current
    }));
    assert_eq!(history[2].plan_tier.as_deref(), Some("plus"));
    assert!(history[2].is_current_plan && history[2].is_current);

    // P2-1: Anti-Nerf must NEVER compare Plus ($1.025) against Pro ($100) baseline!
    assert_eq!(
        cdx.anti_nerf.baseline_4w_usd, None,
        "Plus without prior Plus history must NOT use Pro's $100 baseline"
    );
    assert_eq!(cdx.anti_nerf.delta_vs_baseline_pct, None);
    assert_eq!(
        cdx.anti_nerf.status,
        AntiNerfStatus::Insufficient,
        "Plus must report Insufficient (building baseline), NEVER Tightening -99%"
    );
}

#[test]
fn plan_switch_with_intervening_planless_snapshot_keeps_plus_fixed_window() {
    let now_ms = ts("2026-11-25T15:00:00Z");
    let fixed_start = now_ms - 3 * 60_000;
    let fixed_reset = fixed_start + WEEKLY_MS;

    let mut ledger = Ledger::open_in_memory().unwrap();
    let mk_wk = |id: &str, obs: i64, reset: i64, plan: Option<&str>, used: f64| QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: plan.map(str::to_string),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(used),
        reset_at_ms: Some(reset),
        disabled: false,
        observed_at_ms: obs,
        source_path: None,
    };

    // Pro rolling week (2 snapshots) -> intervening snapshot WITHOUT plan_type -> Plus fixed week!
    ledger
        .upsert_quota_snapshots(&[
            mk_wk(
                "pro-1",
                now_ms - 2 * 86_400_000,
                now_ms - 2 * 86_400_000 + WEEKLY_MS,
                Some("pro"),
                20.0,
            ),
            mk_wk(
                "pro-2",
                now_ms - 86_400_000,
                now_ms - 86_400_000 + WEEKLY_MS,
                Some("pro"),
                40.0,
            ),
            mk_wk(
                "gap-no-plan",
                now_ms - 12 * 3_600_000,
                now_ms - 12 * 3_600_000 + WEEKLY_MS,
                None,
                45.0,
            ),
            mk_wk(
                "plus-1",
                fixed_start + 2 * 60_000,
                fixed_reset,
                Some("plus"),
                5.0,
            ),
        ])
        .unwrap();

    let mk_ev = |id: &str, ts_ms: i64, tokens: u64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: tokens,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 500,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };
    ledger
        .upsert_usage_events(&[
            mk_ev("pro-ev", now_ms - 2 * 86_400_000 + 60_000, 300_000),
            mk_ev("plus-ev", fixed_start + 60_000, 100_000),
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(
        cdx.weekly_quota.as_ref().unwrap().window_mode,
        "fixed",
        "intervening planless snapshot between Pro rolling and Plus fixed must NOT merge segments into rolling"
    );
    assert_eq!(
        cdx.windows.this_week.total_input_tokens, 100_000,
        "Plus fixed week usage must stay 100,000, NOT pull in Pro's 300,000 (400,000)"
    );
}

#[test]
fn weekly_snapshot_without_plan_tier_and_5h_plus_does_not_duplicate_archive_on_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("planless-wk-restart.sqlite");
    let now_ms = ts("2026-11-25T15:00:00Z");
    let fixed_start = now_ms - 2 * 86_400_000;
    let fixed_reset = fixed_start + WEEKLY_MS;

    {
        let mut ledger = Ledger::open(&db_path).unwrap();
        ledger
            .upsert_quota_snapshots(&[
                QuotaSnapshot {
                    id: "cdx:5h-plus".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: Some("plus".into()),
                    window_kind: WindowKind::FiveHour,
                    window_duration_mins: Some(300),
                    used_percent: Some(15.0),
                    reset_at_ms: Some(now_ms + 3 * 3_600_000),
                    disabled: false,
                    observed_at_ms: now_ms - 60_000,
                    source_path: None,
                },
                QuotaSnapshot {
                    id: "cdx:wk-no-plan".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: None,
                    window_kind: WindowKind::Weekly,
                    window_duration_mins: Some(10_080),
                    used_percent: Some(25.0),
                    reset_at_ms: Some(fixed_reset),
                    disabled: false,
                    observed_at_ms: now_ms - 60_000,
                    source_path: None,
                },
            ])
            .unwrap();
        ledger
            .upsert_usage_events(&[UsageEvent {
                id: "cdx:wk-ev".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s1".into(),
                session_title: None,
                timestamp_ms: now_ms - 120_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 100_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 500,
                reasoning_tokens: 0,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r.jsonl".into(),
                source_line: 1,
            }])
            .unwrap();
    }

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();

    // Simulate 3 separate process launches / restarts against the same SQLite file!
    for launch in 1..=3 {
        let mut ledger = Ledger::open(&db_path).unwrap();
        let (vm, _) = build_dashboard(
            &mut ledger,
            &pricing,
            &cfg,
            &HashMap::new(),
            launch,
            now_ms + (launch as i64) * 5_000,
        )
        .unwrap();
        let cycles = ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap();
        assert_eq!(
            cycles.len(),
            1,
            "launch {launch}: weekly_cycle_archive must keep exactly 1 row (no empty + plus duplicate)"
        );
        assert_eq!(
            vm.providers[1].anti_nerf.history_weeks.len(),
            1,
            "launch {launch}: anti_nerf.history_weeks must show exactly 1 entry"
        );
    }

    // Sibling variant: earlier weekly snapshot in the SAME cycle has plan_tier='plus', latest weekly
    // snapshot omits plan_tier -> must ALSO converge on 1 single 'plus' archive row across restarts!
    let db_path2 = dir.path().join("wk-typed-then-untyped.sqlite");
    {
        let mut ledger = Ledger::open(&db_path2).unwrap();
        ledger
            .upsert_quota_snapshots(&[
                QuotaSnapshot {
                    id: "cdx:wk-plus-1".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: Some("plus".into()),
                    window_kind: WindowKind::Weekly,
                    window_duration_mins: Some(10_080),
                    used_percent: Some(20.0),
                    reset_at_ms: Some(fixed_reset),
                    disabled: false,
                    observed_at_ms: now_ms - 120_000,
                    source_path: None,
                },
                QuotaSnapshot {
                    id: "cdx:wk-none-2".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: None,
                    window_kind: WindowKind::Weekly,
                    window_duration_mins: Some(10_080),
                    used_percent: Some(25.0),
                    reset_at_ms: Some(fixed_reset),
                    disabled: false,
                    observed_at_ms: now_ms - 60_000,
                    source_path: None,
                },
            ])
            .unwrap();
        ledger
            .upsert_usage_events(&[UsageEvent {
                id: "cdx:wk-ev-2".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s1".into(),
                session_title: None,
                timestamp_ms: now_ms - 180_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 100_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 500,
                reasoning_tokens: 0,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r.jsonl".into(),
                source_line: 1,
            }])
            .unwrap();
    }
    for launch in 1..=3 {
        let mut ledger = Ledger::open(&db_path2).unwrap();
        let (vm, _) = build_dashboard(
            &mut ledger,
            &pricing,
            &cfg,
            &HashMap::new(),
            launch,
            now_ms + (launch as i64) * 5_000,
        )
        .unwrap();
        let cycles = ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap();
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].plan_tier.as_deref(), Some("plus"));
        assert_eq!(vm.providers[1].anti_nerf.history_weeks.len(), 1);
    }
}

#[test]
fn pre_reset_pro_snapshot_does_not_bleed_plan_tier_into_next_cycle_or_anti_nerf() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("pre-reset-no-bleed.sqlite");
    let reset_boundary = ts("2026-11-25T14:00:00Z");
    let now_ms = reset_boundary + 5 * 60_000;
    let new_cycle_end = reset_boundary + WEEKLY_MS;

    {
        let mut ledger = Ledger::open(&db_path).unwrap();
        // Historical Pro cycles averaging $100 full-week equivalent
        for weeks_ago in [2i64, 1i64] {
            let start = reset_boundary - weeks_ago * WEEKLY_MS;
            ledger
                .upsert_weekly_cycle(&WeeklyCycleRecord {
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    cycle_start_ms: start,
                    cycle_end_ms: start + WEEKLY_MS,
                    max_used_percent: 80.0,
                    used_input_tokens: 40_000_000,
                    used_total_tokens: None,
                    cache_hit_rate_pct: 50.0,
                    used_cost_usd: 80.0,
                    inferred_full_week_usd: Some(100.0),
                    inferred_full_week_input_tokens: Some(50_000_000),
                    inferred_full_week_total_tokens: None,
                    updated_at_ms: start + WEEKLY_MS - 60_000,
                    window_mode: "fixed".into(),
                    plan_tier: Some("pro".into()),
                    ..Default::default()
                })
                .unwrap();
        }

        // Pro weekly snapshot 1 MINUTE BEFORE reset + new cycle Plus 5h snapshot + new cycle
        // weekly snapshot WITHOUT plan_type!
        ledger
            .upsert_quota_snapshots(&[
                QuotaSnapshot {
                    id: "cdx:pro-before-reset".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: Some("pro".into()),
                    window_kind: WindowKind::Weekly,
                    window_duration_mins: Some(10_080),
                    used_percent: Some(80.0),
                    reset_at_ms: Some(reset_boundary),
                    disabled: false,
                    observed_at_ms: reset_boundary - 60_000,
                    source_path: None,
                },
                QuotaSnapshot {
                    id: "cdx:plus-5h-after-reset".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: Some("plus".into()),
                    window_kind: WindowKind::FiveHour,
                    window_duration_mins: Some(300),
                    used_percent: Some(15.0),
                    reset_at_ms: Some(reset_boundary + 5 * 3_600_000),
                    disabled: false,
                    observed_at_ms: reset_boundary + 60_000,
                    source_path: None,
                },
                QuotaSnapshot {
                    id: "cdx:new-wk-no-plan".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: None,
                    window_kind: WindowKind::Weekly,
                    window_duration_mins: Some(10_080),
                    used_percent: Some(20.0),
                    reset_at_ms: Some(new_cycle_end),
                    disabled: false,
                    observed_at_ms: reset_boundary + 60_000,
                    source_path: None,
                },
            ])
            .unwrap();

        // New cycle usage (~$0.205 at 20% -> ~$1.025 full week, which vs Pro $100 would falsely scream -99%!)
        ledger
            .upsert_usage_events(&[UsageEvent {
                id: "cdx:new-wk-ev".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s-new".into(),
                session_title: None,
                timestamp_ms: reset_boundary + 30_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 100_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 500,
                reasoning_tokens: 0,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r.jsonl".into(),
                source_line: 1,
            }])
            .unwrap();
    }

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();

    for launch in 1..=3 {
        let mut ledger = Ledger::open(&db_path).unwrap();
        let (vm, _) = build_dashboard(
            &mut ledger,
            &pricing,
            &cfg,
            &HashMap::new(),
            launch,
            now_ms + (launch as i64) * 5_000,
        )
        .unwrap();
        let cdx = &vm.providers[1];
        assert_eq!(cdx.plan_tier.as_deref(), Some("plus"));
        assert_eq!(
            cdx.anti_nerf.baseline_4w_usd, None,
            "launch {launch}: new planless cycle MUST NOT inherit pre-reset Pro $100 baseline"
        );
        assert_eq!(
            cdx.anti_nerf.status,
            AntiNerfStatus::Insufficient,
            "launch {launch}: MUST NOT falsely flag Tightening -99% against Pro baseline"
        );
        let cycles = ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap();
        let cur = cycles
            .iter()
            .find(|c| c.cycle_start_ms == reset_boundary)
            .expect("new cycle archive row must exist");
        assert_eq!(
            cur.plan_tier, None,
            "launch {launch}: new cycle archive must NOT be tagged 'pro' from pre-reset snapshot"
        );
        assert_eq!(
            cycles.len(),
            3,
            "launch {launch}: 2 Pro + 1 untyped new cycle"
        );
    }
}

#[test]
fn dashboard_rankings_and_timelines_use_their_own_buckets_and_calendar_weeks() {
    use chrono::{Duration, Local, TimeZone};
    let now = Local
        .with_ymd_and_hms(2026, 12, 14, 12, 0, 0)
        .single()
        .unwrap();
    let event = |name: &str, model: &str, tier, at, input| UsageEvent {
        id: name.to_owned(),
        provider: ProviderId::Codex,
        source: "rollout".to_owned(),
        session_id: name.to_owned(),
        session_title: None,
        timestamp_ms: at,
        model: model.to_owned(),
        service_tier: tier,
        uncached_input_tokens: input,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 120,
        reasoning_tokens: 0,
        duration_ms: Some(2_000.0),
        output_duration_ms: Some(1_000.0),
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".to_owned()],
        source_path: String::new(),
        source_line: 0,
    };
    let ts = now.timestamp_millis();
    let mut events = (0..55)
        .map(|i| {
            event(
                &format!("priced-{i}"),
                "gpt-6.2-sol",
                ServiceTier::Standard,
                ts - 400 - i,
                1000,
            )
        })
        .collect::<Vec<_>>();
    events.push(event(
        "fast",
        "gpt-6.2-sol",
        ServiceTier::Fast,
        ts - 200,
        1000,
    ));
    events.push(event(
        "most-tokens",
        "unpriced-audit-model",
        ServiceTier::Standard,
        ts - 100,
        1_000_000,
    ));
    events.push(event(
        "most-recent",
        "gpt-5.6-sol",
        ServiceTier::Standard,
        ts - 1,
        1000,
    ));
    events.push(event(
        "prior-priced",
        "gpt-6.2-sol",
        ServiceTier::Standard,
        (now - Duration::days(14)).timestamp_millis(),
        10_000,
    ));
    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger.upsert_usage_events(&events).unwrap();
    let (view, _) = build_dashboard(
        &mut ledger,
        &PricingCatalog::builtin_only(),
        &AppConfig::default(),
        &HashMap::new(),
        1,
        ts,
    )
    .unwrap();
    let codex = view
        .providers
        .iter()
        .find(|p| p.provider == ProviderId::Codex)
        .unwrap();

    assert_eq!(view.local_date, "2026-12-14");
    let empty = codex
        .weekly
        .iter()
        .find(|w| w.week_start == "2026-12-07")
        .unwrap();
    assert_eq!(empty.requests, 0);
    assert_eq!(empty.wow_cost_delta_pct, Some(-100.0));
    assert_eq!(codex.weekly.last().unwrap().wow_cost_delta_pct, None);

    assert!(!codex.sessions.iter().any(|s| s.session_id == "most-tokens"));
    assert_eq!(codex.sessions_by_tokens[0].session_id, "most-tokens");
    assert_eq!(codex.sessions_by_time[0].session_id, "most-recent");
    let normal = codex
        .tps_by_model_tier
        .iter()
        .find(|t| t.primary_model == "gpt-6.2-sol" && t.service_tier == ServiceTier::Standard)
        .unwrap();
    let fast = codex
        .tps_by_model_tier
        .iter()
        .find(|t| t.primary_model == "gpt-6.2-sol" && t.service_tier == ServiceTier::Fast)
        .unwrap();
    assert_eq!(normal.history_7d_samples.len(), 55);
    assert_eq!(fast.history_7d_samples.len(), 1);
    assert_eq!(fast.baseline_7d_p50_tps, Some(120.0));
}

#[test]
fn completed_fixed_weekly_cycle_backfills_total_tokens_and_baseline() {
    let prev_end = ts("2026-11-29T23:00:00Z");
    let prev_start = prev_end - WEEKLY_MS;
    let cur_end = prev_end + WEEKLY_MS;
    let now_ms = prev_end + 2 * 86_400_000; // 2 days into current cycle

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Previous completed fixed cycle (2 snapshots so fixed mode is confirmed; ended at 50% used)
    // + current active fixed cycle (20% used)
    ledger
        .upsert_quota_snapshots(&[
            QuotaSnapshot {
                id: "prev-wk-1".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(25.0),
                reset_at_ms: Some(prev_end),
                disabled: false,
                observed_at_ms: prev_start + 2 * 86_400_000,
                source_path: None,
            },
            QuotaSnapshot {
                id: "prev-wk-2".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(50.0),
                reset_at_ms: Some(prev_end),
                disabled: false,
                observed_at_ms: prev_end - 60_000,
                source_path: None,
            },
            QuotaSnapshot {
                id: "cur-wk-1".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(20.0),
                reset_at_ms: Some(cur_end),
                disabled: false,
                observed_at_ms: now_ms - 60_000,
                source_path: None,
            },
        ])
        .unwrap();

    // Previous cycle usage: 100k uncached + 900k cached (90% cache hit) + 50k output = 1.05M total
    // Current cycle usage: 40k uncached + 360k cached (90% cache hit) + 20k output = 420k total
    ledger
        .upsert_usage_events(&[
            UsageEvent {
                id: "prev-ev-1".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s-prev".into(),
                session_title: None,
                timestamp_ms: prev_end - 120_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 100_000,
                cache_read_tokens: 900_000,
                cache_write_tokens: 0,
                output_tokens: 50_000,
                reasoning_tokens: 0,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r-prev.jsonl".into(),
                source_line: 1,
            },
            UsageEvent {
                id: "cur-ev-1".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s-cur".into(),
                session_title: None,
                timestamp_ms: now_ms - 120_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 40_000,
                cache_read_tokens: 360_000,
                cache_write_tokens: 0,
                output_tokens: 20_000,
                reasoning_tokens: 0,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r-cur.jsonl".into(),
                source_line: 1,
            },
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];

    assert_eq!(cdx.anti_nerf.history_weeks.len(), 2);
    let prev = &cdx.anti_nerf.history_weeks[0];
    let cur = &cdx.anti_nerf.history_weeks[1];

    assert!(!prev.is_current);
    assert_eq!(prev.cycle_start_ms, prev_start);
    assert_eq!(prev.cycle_end_ms, prev_end);
    assert!((prev.max_used_percent - 50.0).abs() < 1e-6);
    assert_eq!(prev.used_input_tokens, 1_000_000);
    assert_eq!(prev.used_total_tokens, Some(1_050_000));
    assert_eq!(prev.inferred_full_week_input_tokens, Some(2_000_000));
    assert_eq!(prev.inferred_full_week_total_tokens, Some(2_100_000));
    assert!((prev.cache_hit_rate_pct - 90.0).abs() < 1e-6);

    assert!(cur.is_current);
    assert!((cur.max_used_percent - 20.0).abs() < 1e-6);
    assert_eq!(cur.used_total_tokens, Some(420_000));
    assert_eq!(cur.inferred_full_week_total_tokens, Some(2_100_000));
    assert_eq!(cdx.anti_nerf.status, AntiNerfStatus::Normal);
    assert!(cdx.anti_nerf.baseline_4w_usd.is_some());
    assert!(cdx.anti_nerf.delta_vs_baseline_pct.unwrap().abs() < 0.05);

    // Persisted in SQLite with total tokens, atomic breakdown, and model mix intact across reload
    let saved = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].used_total_tokens, Some(1_050_000));
    assert_eq!(saved[0].used_output_tokens, Some(50_000));
    assert_eq!(saved[0].used_cache_read_tokens, Some(900_000));
    assert_eq!(saved[0].requests, Some(1));
    assert_eq!(saved[0].models.len(), 1);
    assert_eq!(saved[0].models[0].model_id, "gpt-6.2-sol");
    assert!((saved[0].models[0].cost_share_pct - 100.0).abs() < 1e-6);
    assert_eq!(saved[0].inferred_full_week_total_tokens, Some(2_100_000));
    assert_eq!(saved[1].used_total_tokens, Some(420_000));
    assert_eq!(cdx.anti_nerf.baseline_sample_count, 1);
}

#[test]
fn superseded_early_reset_cycle_backfills_details_models_and_joins_baseline() {
    // Models the real-world 5-day reset shift:
    // Cycle 1: 12/01 ~ 12/08 (nominal reset still in the future at now = 12/06!),
    // superseded early by Cycle 2: 12/06 ~ 12/13.
    let c1_start = ts("2026-12-01T10:00:00Z");
    let c1_end = c1_start + WEEKLY_MS; // 12/08 (future relative to now!)
    let c2_start = ts("2026-12-06T01:00:00Z");
    let c2_end = c2_start + WEEKLY_MS; // 12/13
    let now_ms = ts("2026-12-06T03:00:00Z");

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Seed a legacy pre-upgrade archive row for Cycle 1 (missing total_tokens, atomic fields, models,
    // and with an old now_ms updated_at_ms slightly after c2_start).
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: c1_start,
            cycle_end_ms: c1_end,
            max_used_percent: 50.0,
            used_input_tokens: 1_000_000,
            cache_hit_rate_pct: 90.0,
            used_cost_usd: 1.0,
            inferred_full_week_usd: Some(2.0),
            inferred_full_week_input_tokens: Some(2_000_000),
            updated_at_ms: c2_start + 30 * 60_000,
            window_mode: "fixed".into(),
            plan_tier: Some("plus".into()),
            ..Default::default()
        })
        .unwrap();

    // Retained snapshots show Cycle 1 was fixed and ended at 12/05 before Cycle 2 started on 12/06.
    ledger
        .upsert_quota_snapshots(&[
            QuotaSnapshot {
                id: "c1-s1".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(25.0),
                reset_at_ms: Some(c1_end),
                disabled: false,
                observed_at_ms: c1_start + 2 * 86_400_000,
                source_path: None,
            },
            QuotaSnapshot {
                id: "c1-s2".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(50.0),
                reset_at_ms: Some(c1_end),
                disabled: false,
                observed_at_ms: c2_start - 3_600_000, // 1h before Cycle 2 started
                source_path: None,
            },
            QuotaSnapshot {
                id: "c2-s1".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(20.0),
                reset_at_ms: Some(c2_end),
                disabled: false,
                observed_at_ms: now_ms - 60_000,
                source_path: None,
            },
        ])
        .unwrap();

    // Cycle 1 used TWO models (gpt-5.6-sol + gpt-6.2-sol) summing to 1,000,000 input + 50,000 output.
    ledger
        .upsert_usage_events(&[
            UsageEvent {
                id: "c1-e1".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s1".into(),
                session_title: None,
                timestamp_ms: c1_start + 86_400_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 60_000,
                cache_read_tokens: 540_000,
                cache_write_tokens: 0,
                output_tokens: 30_000,
                reasoning_tokens: 10_000,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r1.jsonl".into(),
                source_line: 1,
            },
            UsageEvent {
                id: "c1-e2".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s1".into(),
                session_title: None,
                timestamp_ms: c2_start - 7_200_000,
                model: "gpt-5.6-sol".into(),
                service_tier: ServiceTier::Fast,
                uncached_input_tokens: 40_000,
                cache_read_tokens: 360_000,
                cache_write_tokens: 0,
                output_tokens: 20_000,
                reasoning_tokens: 5_000,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r1.jsonl".into(),
                source_line: 2,
            },
            UsageEvent {
                id: "c2-e1".into(),
                provider: ProviderId::Codex,
                source: "rollout".into(),
                session_id: "s2".into(),
                session_title: None,
                timestamp_ms: now_ms - 120_000,
                model: "gpt-6.2-sol".into(),
                service_tier: ServiceTier::Standard,
                uncached_input_tokens: 40_000,
                cache_read_tokens: 360_000,
                cache_write_tokens: 0,
                output_tokens: 20_000,
                reasoning_tokens: 0,
                duration_ms: None,
                output_duration_ms: None,
                response_end_ms: None,
                response_received_at_ms: None,
                limit_ids: vec!["codex".into()],
                source_path: "r2.jsonl".into(),
                source_line: 1,
            },
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];

    assert_eq!(cdx.anti_nerf.history_weeks.len(), 2);
    let c1 = &cdx.anti_nerf.history_weeks[0];
    // Superseded Cycle 1 must have backfilled total tokens, atomic counts, both models,
    // AND clamped its end boundary to Cycle 2's actual start (12/06 instead of nominal 12/08)!
    assert!(!c1.is_current);
    assert_eq!(c1.cycle_end_ms, c2_start);
    assert_eq!(c1.used_total_tokens, Some(1_050_000));
    assert_eq!(c1.used_output_tokens, Some(50_000));
    assert_eq!(c1.used_reasoning_tokens, Some(15_000));
    assert_eq!(c1.requests, Some(2));
    assert_eq!(c1.models.len(), 2);
    assert!(c1.models.iter().any(|m| m.model_id == "gpt-6.2-sol"));
    assert!(c1
        .models
        .iter()
        .any(|m| m.model_id == "gpt-5.6-sol" && m.service_tier == ServiceTier::Fast));
    // And Cycle 1 (fully finished before Cycle 2 started) must join Cycle 2's baseline!
    assert_eq!(cdx.anti_nerf.baseline_sample_count, 1);
    assert!(cdx.anti_nerf.baseline_4w_usd.is_some());
    let saved_c1 = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap()
        .into_iter()
        .find(|c| c.cycle_start_ms == c1_start)
        .unwrap();
    assert_eq!(saved_c1.cycle_end_ms, c2_start);
}

#[test]
fn watcher_archives_older_than_14d_codex_weekly_cycle_before_snapshot_prune() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    let now_ms = ts("2026-12-06T12:00:00Z");
    let old_end = ts("2026-11-15T12:00:00Z"); // 21 days ago (>14d snapshot retention!)
    let old_s1 = old_end - 3 * 86_400_000;
    let old_s2 = old_end - 3_600_000;
    let cur_end = now_ms + 5 * 86_400_000;

    let old_rollout =
        sessions.join("rollout-2026-11-14-11111111-2222-3333-4444-555555555555.jsonl");
    let old_s1_iso = chrono::DateTime::<Utc>::from_timestamp_millis(old_s1)
        .unwrap()
        .to_rfc3339();
    let old_s2_iso = chrono::DateTime::<Utc>::from_timestamp_millis(old_s2)
        .unwrap()
        .to_rfc3339();
    let old_end_secs = old_end / 1_000;
    let old_content = format!(
        "{}\n{}\n",
        format_args!(
            r#"{{"timestamp":"{old_s1_iso}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":200000,"cached_input_tokens":180000,"output_tokens":5000}},"total_token_usage":{{"input_tokens":200000,"cached_input_tokens":180000,"output_tokens":5000}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","secondary":{{"used_percent":20,"window_minutes":10080,"resets_at":{old_end_secs}}}}}}}}}"#
        ),
        format_args!(
            r#"{{"timestamp":"{old_s2_iso}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":300000,"cached_input_tokens":270000,"output_tokens":10000}},"total_token_usage":{{"input_tokens":500000,"cached_input_tokens":450000,"output_tokens":15000}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","secondary":{{"used_percent":50,"window_minutes":10080,"resets_at":{old_end_secs}}}}}}}}}"#
        )
    );
    fs::write(&old_rollout, old_content).unwrap();

    let cur_rollout =
        sessions.join("rollout-2026-12-06-11111111-2222-3333-4444-666666666666.jsonl");
    let cur_iso = chrono::DateTime::<Utc>::from_timestamp_millis(now_ms - 60_000)
        .unwrap()
        .to_rfc3339();
    let cur_end_secs = cur_end / 1_000;
    let cur_content = format!(
        "{}\n",
        format_args!(
            r#"{{"timestamp":"{cur_iso}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":100000,"cached_input_tokens":90000,"output_tokens":3000}},"total_token_usage":{{"input_tokens":100000,"cached_input_tokens":90000,"output_tokens":3000}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","secondary":{{"used_percent":10,"window_minutes":10080,"resets_at":{cur_end_secs}}}}}}}}}"#
        )
    );
    fs::write(&cur_rollout, cur_content).unwrap();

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

    let (_, vm, _, _) = engine.refresh_once_at(true, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(
        cdx.anti_nerf.history_weeks.len(),
        2,
        "21-day-old completed cycle must be archived before 14-day snapshot prune deletes its snapshots"
    );
    let old = &cdx.anti_nerf.history_weeks[0];
    assert!(!old.is_current);
    assert!((old.max_used_percent - 50.0).abs() < 1e-6);
    assert_eq!(old.used_total_tokens, Some(515_000));
    assert_eq!(old.inferred_full_week_total_tokens, Some(1_030_000));
    assert_eq!(old.requests, Some(2));
    assert_eq!(old.models.len(), 1);
    // Raw >14d snapshots are still properly pruned!
    let remaining_snaps = engine
        .ledger
        .load_quota_snapshots(Some(ProviderId::Codex), None)
        .unwrap();
    assert!(
        remaining_snaps
            .iter()
            .all(|s| s.observed_at_ms >= now_ms - 14 * 86_400_000),
        "raw snapshots older than 14 days must still be pruned"
    );
}

#[test]
fn retention_boundary_partial_cycle_is_not_archived_into_baseline() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join(".codex");
    let sessions = codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    // usage_retention_days = 15 => cutoff is now - 15d.
    // Historical cycle starts at now - 17d and ends at now - 10d (straddles the 15d cutoff!):
    // 8,000 input before cutoff + 2,000 input after cutoff at 50% weekly quota.
    let now_ms = ts("2026-12-06T12:00:00Z");
    let old_start = now_ms - 17 * 86_400_000;
    let old_end = old_start + WEEKLY_MS; // now - 10d
    let cur_end = now_ms + 5 * 86_400_000;

    let iso = |ms: i64| {
        chrono::DateTime::<Utc>::from_timestamp_millis(ms)
            .unwrap()
            .to_rfc3339()
    };
    let old_end_secs = old_end / 1_000;
    let cur_end_secs = cur_end / 1_000;
    let old_rollout =
        sessions.join("rollout-2026-11-20-11111111-2222-3333-4444-777777777777.jsonl");
    fs::write(
        &old_rollout,
        format!(
            "{}\n{}\n",
            format_args!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":8000,"cached_input_tokens":0,"output_tokens":100}},"total_token_usage":{{"input_tokens":8000,"cached_input_tokens":0,"output_tokens":100}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","secondary":{{"used_percent":40,"window_minutes":10080,"resets_at":{old_end_secs}}}}}}}}}"#,
                iso(old_start + 86_400_000) // now - 16d (older than 15d retention!)
            ),
            format_args!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":2000,"cached_input_tokens":0,"output_tokens":50}},"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":150}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","secondary":{{"used_percent":50,"window_minutes":10080,"resets_at":{old_end_secs}}}}}}}}}"#,
                iso(old_end - 3_600_000) // now - 10d (inside 15d retention!)
            ),
        ),
    )
    .unwrap();

    let cur_rollout =
        sessions.join("rollout-2026-12-06-11111111-2222-3333-4444-888888888888.jsonl");
    fs::write(
        &cur_rollout,
        format!(
            "{}\n",
            format_args!(
                r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","model":"gpt-6.2-sol","info":{{"last_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":150}},"total_token_usage":{{"input_tokens":10000,"cached_input_tokens":0,"output_tokens":150}}}},"rate_limits":{{"limit_id":"codex","plan_type":"plus","secondary":{{"used_percent":50,"window_minutes":10080,"resets_at":{cur_end_secs}}}}}}}}}"#,
                iso(now_ms - 60_000)
            ),
        ),
    )
    .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    cfg.codex.codex_home = Some(codex_home);
    cfg.usage_retention_days = 15;
    cfg.snapshot_retention_days = 8;
    let mut engine = QuotaEngine::new(
        cfg,
        dir.path().join("cfg.toml"),
        dir.path().join("fetched.toml"),
        Ledger::open_in_memory().unwrap(),
    )
    .unwrap();

    let (_, vm, _, _) = engine.refresh_once_at(true, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(
        cdx.anti_nerf.history_weeks.len(),
        1,
        "cycle straddling usage_retention_days boundary must NOT be archived with partial 2,000 tokens"
    );
    assert!(cdx.anti_nerf.history_weeks[0].is_current);
    assert_eq!(cdx.anti_nerf.baseline_4w_usd, None);
    assert_eq!(cdx.anti_nerf.delta_vs_baseline_pct, None);
}

#[test]
fn expired_sparse_rolling_cycle_after_14d_prune_does_not_duplicate_as_fixed() {
    let now_ms = ts("2026-12-06T12:00:00Z");
    let roll_start = now_ms - 10 * 86_400_000;
    let snap_obs = now_ms - 8 * 86_400_000; // inside rolling week, reset = snap_obs + 7d = now - 1d (EXPIRED!)

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Persisted rolling archive row from earlier refreshes
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: roll_start,
            cycle_end_ms: roll_start + WEEKLY_MS,
            max_used_percent: 40.0,
            used_input_tokens: 100_000,
            used_total_tokens: Some(102_000),
            cache_hit_rate_pct: 0.0,
            used_cost_usd: 0.22,
            inferred_full_week_usd: Some(0.55),
            inferred_full_week_input_tokens: Some(250_000),
            inferred_full_week_total_tokens: Some(255_000),
            updated_at_ms: snap_obs,
            window_mode: "rolling".into(),
            plan_tier: Some("pro".into()),
            ..Default::default()
        })
        .unwrap();
    // Only 1 surviving rolling snapshot left after prune, and its reset_at_ms is already in the past!
    ledger
        .upsert_quota_snapshots(&[QuotaSnapshot {
            id: "roll-sole-expired".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("pro".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(40.0),
            reset_at_ms: Some(snap_obs + WEEKLY_MS),
            disabled: false,
            observed_at_ms: snap_obs,
            source_path: None,
        }])
        .unwrap();
    ledger
        .upsert_usage_events(&[UsageEvent {
            id: "roll-ev-1".into(),
            provider: ProviderId::Codex,
            source: "rollout".into(),
            session_id: "s1".into(),
            session_title: None,
            timestamp_ms: snap_obs - 60_000,
            model: "gpt-6.2-sol".into(),
            service_tier: ServiceTier::Standard,
            uncached_input_tokens: 100_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 2_000,
            reasoning_tokens: 0,
            duration_ms: None,
            output_duration_ms: None,
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: vec!["codex".into()],
            source_path: "r.jsonl".into(),
            source_line: 1,
        }])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let _ = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();

    let saved = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(
        saved.len(),
        1,
        "expired 1-snapshot rolling cycle must NOT spawn a duplicate fixed archive row"
    );
    assert_eq!(saved[0].window_mode, "rolling");
    assert_eq!(saved[0].cycle_start_ms, roll_start);
}

#[test]
fn mid_cycle_quota_drop_anchors_on_peak_and_never_false_triggers_tightening() {
    let prev_end = ts("2026-11-29T12:00:00Z");
    let prev_start = prev_end - WEEKLY_MS;
    let cur_end = prev_end + WEEKLY_MS;
    let now_ms = prev_end + 2 * 86_400_000;

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Previous fixed cycle reached 50% at day 3, then dropped to 5% at day 5 with the same reset_at_ms!
    ledger
        .upsert_quota_snapshots(&[
            QuotaSnapshot {
                id: "prev-peak-50".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(50.0),
                reset_at_ms: Some(prev_end),
                disabled: false,
                observed_at_ms: prev_start + 3 * 86_400_000,
                source_path: None,
            },
            QuotaSnapshot {
                id: "prev-drop-5".into(),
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
                reset_at_ms: Some(prev_end),
                disabled: false,
                observed_at_ms: prev_start + 5 * 86_400_000,
                source_path: None,
            },
            QuotaSnapshot {
                id: "cur-50".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(50.0),
                reset_at_ms: Some(cur_end),
                disabled: false,
                observed_at_ms: now_ms - 60_000,
                source_path: None,
            },
        ])
        .unwrap();

    // Identical usage in previous cycle (before the 50% peak) and current cycle (before 50%)
    let mk_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 1_000_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 10_000,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };
    ledger
        .upsert_usage_events(&[
            mk_ev("prev-ev", prev_start + 2 * 86_400_000),
            mk_ev("cur-ev", now_ms - 120_000),
        ])
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();
    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];

    assert_eq!(cdx.anti_nerf.history_weeks.len(), 2);
    let prev = &cdx.anti_nerf.history_weeks[0];
    let cur = &cdx.anti_nerf.history_weeks[1];
    assert!((prev.max_used_percent - 50.0).abs() < 1e-6);
    assert!(
        (prev.inferred_full_week_usd.unwrap() - cur.inferred_full_week_usd.unwrap()).abs() < 1e-6,
        "dropped 5% reading must NOT inflate previous cycle full-week USD by 10x"
    );
    assert_eq!(cdx.anti_nerf.status, AntiNerfStatus::Normal);
    assert!(cdx.anti_nerf.delta_vs_baseline_pct.unwrap().abs() < 0.05);
}

#[test]
fn hydrated_legacy_cycle_details_persist_and_survive_usage_prune() {
    let old_start = ts("2026-11-20T00:00:00Z");
    let old_end = old_start + WEEKLY_MS;
    let t1 = ts("2026-12-10T00:00:00Z"); // within 90d retention
    let t2 = ts("2027-04-01T00:00:00Z"); // well past 90d retention!

    let pricing = PricingCatalog::builtin_only();
    let legacy_ev = UsageEvent {
        id: "legacy-ev".into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s-old".into(),
        session_title: None,
        timestamp_ms: old_start + 86_400_000,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 100_000,
        cache_read_tokens: 900_000,
        cache_write_tokens: 0,
        output_tokens: 40_000,
        reasoning_tokens: 12_000,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r-old.jsonl".into(),
        source_line: 1,
    };
    let matching_cost = pricing.calculate_event(&legacy_ev).total_usd;
    assert!(
        matching_cost > 0.1,
        "test event must resolve to real non-zero builtin pricing"
    );

    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: old_start,
            cycle_end_ms: old_end,
            max_used_percent: 50.0,
            used_input_tokens: 1_000_000,
            cache_hit_rate_pct: 90.0,
            used_cost_usd: matching_cost,
            inferred_full_week_usd: Some(matching_cost * 2.0),
            inferred_full_week_input_tokens: Some(2_000_000),
            updated_at_ms: old_end - 60_000,
            window_mode: "fixed".into(),
            plan_tier: Some("plus".into()),
            ..Default::default()
        })
        .unwrap();
    ledger.upsert_usage_events(&[legacy_ev]).unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;

    // First build hydrates legacy row AND persists hydrated columns back to SQLite.
    let (vm1, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, t1).unwrap();
    assert_eq!(
        vm1.providers[1].anti_nerf.history_weeks[0].used_total_tokens,
        Some(1_040_000)
    );
    assert_eq!(vm1.providers[1].anti_nerf.history_weeks[0].models.len(), 1);
    assert!(
        (vm1.providers[1].anti_nerf.history_weeks[0].models[0].cost_usd - matching_cost).abs()
            < 1e-6
    );

    // Prune raw usage_events well past 90-day retention!
    ledger.prune(t2, 90, 14).unwrap();
    assert!(ledger
        .load_usage_events(Some(ProviderId::Codex), None)
        .unwrap()
        .is_empty());

    // After raw events are gone, hydrated details MUST still survive from SQLite!
    let (vm2, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 2, t2).unwrap();
    let row = &vm2.providers[1].anti_nerf.history_weeks[0];
    assert_eq!(row.used_total_tokens, Some(1_040_000));
    assert_eq!(row.used_output_tokens, Some(40_000));
    assert_eq!(row.used_reasoning_tokens, Some(12_000));
    assert_eq!(row.requests, Some(1));
    assert_eq!(row.models.len(), 1);
    assert_eq!(row.models[0].model_id, "gpt-6.2-sol");
}

#[test]
fn hydrated_legacy_cycle_skips_inconsistent_model_costs_when_pricing_changed() {
    let old_start = ts("2026-11-20T00:00:00Z");
    let old_end = old_start + WEEKLY_MS;
    let t1 = ts("2026-12-10T00:00:00Z");
    let t2 = ts("2027-04-01T00:00:00Z");

    let pricing = PricingCatalog::builtin_only();
    let raw_ev = UsageEvent {
        id: "legacy-price-changed".into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s-old".into(),
        session_title: None,
        timestamp_ms: old_start + 86_400_000,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 4_000_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 20_000,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r-old.jsonl".into(),
        source_line: 1,
    };
    let current_price_usd = pricing.calculate_event(&raw_ev).total_usd;
    assert!(
        current_price_usd > 1.0 && (current_price_usd - 42.0).abs() > 10.0,
        "test event should have non-zero current pricing clearly diverging from archived $42 (got {current_price_usd:.2})"
    );

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Legacy archive recorded $42 under older pricing, while current pricing is ~$8.20.
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: old_start,
            cycle_end_ms: old_end,
            max_used_percent: 50.0,
            used_input_tokens: 4_000_000,
            cache_hit_rate_pct: 0.0,
            used_cost_usd: 42.0,
            inferred_full_week_usd: Some(84.0),
            inferred_full_week_input_tokens: Some(8_000_000),
            updated_at_ms: old_end - 60_000,
            window_mode: "fixed".into(),
            plan_tier: Some("plus".into()),
            ..Default::default()
        })
        .unwrap();
    ledger.upsert_usage_events(&[raw_ev]).unwrap();

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;

    let (vm1, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, t1).unwrap();
    let row1 = &vm1.providers[1].anti_nerf.history_weeks[0];
    assert_eq!(row1.used_total_tokens, Some(4_020_000));
    assert_eq!(row1.requests, Some(1));
    assert!((row1.used_cost_usd - 42.0).abs() < 1e-6);
    assert!(
        row1.models.is_empty(),
        "must NOT persist contradictory $8 / 100% model breakdown under a $42 archived total"
    );

    // After raw events are pruned, token details survive while models remain empty in SQLite.
    ledger.prune(t2, 90, 14).unwrap();
    let (vm2, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 2, t2).unwrap();
    let row2 = &vm2.providers[1].anti_nerf.history_weeks[0];
    assert_eq!(row2.used_total_tokens, Some(4_020_000));
    assert_eq!(row2.requests, Some(1));
    assert!((row2.used_cost_usd - 42.0).abs() < 1e-6);
    assert!(row2.models.is_empty());
    let saved = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert!(saved[0].models.is_empty());
}

#[test]
fn same_plan_switch_from_rolling_to_fixed_archives_subsequent_fixed_cycles_after_prune() {
    let day0 = ts("2026-11-20T00:00:00Z");
    let roll_end = day0 + WEEKLY_MS; // day 7
    let f1_start = roll_end; // day 7
    let f1_end = f1_start + WEEKLY_MS; // day 14
    let f2_start = f1_end; // day 14
    let f2_end = f2_start + WEEKLY_MS; // day 21
    let f3_start = f2_end; // day 21
    let f3_end = f3_start + WEEKLY_MS; // day 28
    let now_ms = f3_start + 4 * 86_400_000; // day 25

    let mk_snap = |id: &str, obs: i64, reset: i64, used: f64| QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("pro".into()),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(used),
        reset_at_ms: Some(reset),
        disabled: false,
        observed_at_ms: obs,
        source_path: None,
    };
    let mk_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 1_000_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 10_000,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = PricingCatalog::builtin_only();

    // Variant A: surviving rolling snapshot on day 6 + single-snapshot fixed cycles F1, F2, F3
    let mut ledger = Ledger::open_in_memory().unwrap();
    let sample_cost = pricing
        .calculate_event(&mk_ev("ref", day0 + 86_400_000))
        .total_usd;
    assert!(
        sample_cost > 1.0,
        "reference event must resolve to real non-zero builtin pricing"
    );
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: day0,
            cycle_end_ms: roll_end,
            max_used_percent: 50.0,
            used_input_tokens: 1_000_000,
            used_total_tokens: Some(1_010_000),
            cache_hit_rate_pct: 0.0,
            used_cost_usd: sample_cost,
            inferred_full_week_usd: Some(sample_cost * 2.0),
            inferred_full_week_input_tokens: Some(2_000_000),
            inferred_full_week_total_tokens: Some(2_020_000),
            updated_at_ms: day0 + 6 * 86_400_000,
            window_mode: "rolling".into(),
            plan_tier: Some("pro".into()),
            ..Default::default()
        })
        .unwrap();
    ledger
        .upsert_quota_snapshots(&[
            mk_snap(
                "roll-surviving",
                day0 + 6 * 86_400_000,
                day0 + 6 * 86_400_000 + WEEKLY_MS,
                50.0,
            ),
            mk_snap("f1-snap", f1_start + 4 * 86_400_000, f1_end, 50.0),
            mk_snap("f2-snap", f2_start + 4 * 86_400_000, f2_end, 50.0),
            mk_snap("f3-snap", now_ms - 60_000, f3_end, 50.0),
        ])
        .unwrap();
    ledger
        .upsert_usage_events(&[
            mk_ev("roll-ev", day0 + 6 * 86_400_000),
            mk_ev("f1-ev", f1_start + 2 * 86_400_000),
            mk_ev("f2-ev", f2_start + 2 * 86_400_000),
            mk_ev("f3-ev", now_ms - 120_000),
        ])
        .unwrap();

    let (vm, _) = build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    let cdx = &vm.providers[1];
    assert_eq!(
        cdx.anti_nerf.baseline_sample_count, 3,
        "rolling archive + 2 subsequent fixed cycles must all enter baseline (3 samples)"
    );
    let saved = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(
        saved.len(),
        4,
        "1 rolling + 3 fixed cycles without duplicating the surviving rolling snapshot"
    );
    assert_eq!(saved[0].window_mode, "rolling");
    assert_eq!(saved[1].window_mode, "fixed");
    assert_eq!(saved[1].cycle_start_ms, f1_start);
    assert_eq!(saved[2].window_mode, "fixed");
    assert_eq!(saved[2].cycle_start_ms, f2_start);
    assert_eq!(saved[3].window_mode, "fixed");
    assert_eq!(saved[3].cycle_start_ms, f3_start);

    // Variant B: rolling snapshots already pruned, F1 falls inside < roll_end + WEEKLY_MS
    let mut ledger_b = Ledger::open_in_memory().unwrap();
    ledger_b
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: day0,
            cycle_end_ms: roll_end,
            max_used_percent: 50.0,
            used_input_tokens: 1_000_000,
            used_total_tokens: Some(1_010_000),
            cache_hit_rate_pct: 0.0,
            used_cost_usd: sample_cost,
            inferred_full_week_usd: Some(sample_cost * 2.0),
            inferred_full_week_input_tokens: Some(2_000_000),
            inferred_full_week_total_tokens: Some(2_020_000),
            updated_at_ms: day0 + 6 * 86_400_000,
            window_mode: "rolling".into(),
            plan_tier: Some("pro".into()),
            ..Default::default()
        })
        .unwrap();
    ledger_b
        .upsert_quota_snapshots(&[
            mk_snap("f1-snap", f1_start + 3 * 86_400_000, f1_end, 50.0),
            mk_snap("f2-snap", f2_start + 3 * 86_400_000, f2_end, 50.0),
            mk_snap("f3-snap", now_ms - 60_000, f3_end, 50.0),
        ])
        .unwrap();
    ledger_b
        .upsert_usage_events(&[
            mk_ev("f1-ev", f1_start + 2 * 86_400_000),
            mk_ev("f2-ev", f2_start + 2 * 86_400_000),
            mk_ev("f3-ev", now_ms - 120_000),
        ])
        .unwrap();

    let (vm_b, _) =
        build_dashboard(&mut ledger_b, &pricing, &cfg, &HashMap::new(), 1, now_ms).unwrap();
    assert_eq!(vm_b.providers[1].anti_nerf.baseline_sample_count, 3);
    assert_eq!(vm_b.providers[1].anti_nerf.history_weeks.len(), 4);
}

#[test]
fn active_fixed_cycle_quota_drop_keeps_live_radar_and_capacity_anchored_on_peak() {
    let prev_start = ts("2026-11-22T00:00:00Z");
    let prev_end = prev_start + WEEKLY_MS; // 11-29
    let cur_start = prev_end;
    let cur_end = cur_start + WEEKLY_MS; // 12-06
    let t1 = cur_start + 2 * 86_400_000;
    let t2 = cur_start + 3 * 86_400_000;

    let pricing = PricingCatalog::builtin_only();
    let mk_ev = |id: &str, ts_ms: i64| UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s1".into(),
        session_title: None,
        timestamp_ms: ts_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: 4_000_000, // $8.00 at $2/M
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };
    let ev_cur = mk_ev("cur-ev", cur_start + 86_400_000);
    let cost_50 = pricing.calculate_event(&ev_cur).total_usd; // $8.00
    let expected_full = cost_50 * 2.0; // $16.00

    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;

    let mut ledger = Ledger::open_in_memory().unwrap();
    // Baseline week: $8 at 50% -> $16 full-week
    ledger
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: prev_start,
            cycle_end_ms: prev_end,
            max_used_percent: 50.0,
            used_input_tokens: 4_000_000,
            used_total_tokens: Some(4_000_000),
            cache_hit_rate_pct: 0.0,
            used_cost_usd: cost_50,
            inferred_full_week_usd: Some(expected_full),
            inferred_full_week_input_tokens: Some(8_000_000),
            inferred_full_week_total_tokens: Some(8_000_000),
            updated_at_ms: prev_end - 60_000,
            window_mode: "fixed".into(),
            plan_tier: Some("plus".into()),
            ..Default::default()
        })
        .unwrap();
    ledger
        .upsert_usage_events(std::slice::from_ref(&ev_cur))
        .unwrap();
    // Step 1: current fixed cycle reaches 50%
    ledger
        .upsert_quota_snapshots(&[QuotaSnapshot {
            id: "cur-peak-50".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("plus".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(50.0),
            reset_at_ms: Some(cur_end),
            disabled: false,
            observed_at_ms: t1,
            source_path: None,
        }])
        .unwrap();

    let (vm1, _) =
        build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, t1 + 60_000).unwrap();
    assert!(
        (vm1.providers[1].anti_nerf.inferred_full_week_usd.unwrap() - expected_full).abs() < 0.01
    );
    assert_eq!(vm1.providers[1].anti_nerf.status, AntiNerfStatus::Normal);

    // Step 2: reading drops from 50% -> 20% in the SAME fixed cycle with zero new usage!
    ledger
        .upsert_quota_snapshots(&[QuotaSnapshot {
            id: "cur-drop-20".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("plus".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(20.0),
            reset_at_ms: Some(cur_end),
            disabled: false,
            observed_at_ms: t2,
            source_path: None,
        }])
        .unwrap();

    let (vm2, _) =
        build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 2, t2 + 60_000).unwrap();
    let cdx2 = &vm2.providers[1];
    assert_eq!(cdx2.weekly_quota.as_ref().unwrap().used_percent, Some(20.0));
    assert!(
        (cdx2.anti_nerf.inferred_full_week_usd.unwrap() - expected_full).abs() < 0.01,
        "live radar must stay anchored near ${expected_full:.2}, never jump to $40 on 50%->20% drop"
    );
    assert_eq!(cdx2.anti_nerf.status, AntiNerfStatus::Normal);
    assert!(cdx2.anti_nerf.delta_vs_baseline_pct.unwrap().abs() < 0.05);
    assert_eq!(
        cdx2.capacity.inferred_full_week_input_tokens,
        Some(8_000_000)
    );

    // Step 3: even if the earlier 50% snapshot is gone and only the 20% snapshot remains while
    // SQLite holds the 50% archive peak, live radar must STILL stay anchored on $16 (Normal).
    let mut ledger_archived_only = Ledger::open_in_memory().unwrap();
    for cycle in ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap()
    {
        ledger_archived_only.upsert_weekly_cycle(&cycle).unwrap();
    }
    ledger_archived_only
        .upsert_usage_events(std::slice::from_ref(&ev_cur))
        .unwrap();
    ledger_archived_only
        .upsert_quota_snapshots(&[QuotaSnapshot {
            id: "cur-drop-20-only".into(),
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            bucket_label: None,
            bucket_kind: QuotaBucketKind::Account,
            source_kind: QuotaSourceKind::Rollout,
            is_account_primary: true,
            plan_tier: Some("plus".into()),
            window_kind: WindowKind::Weekly,
            window_duration_mins: Some(10_080),
            used_percent: Some(20.0),
            reset_at_ms: Some(cur_end),
            disabled: false,
            observed_at_ms: t2,
            source_path: None,
        }])
        .unwrap();
    let (vm3, _) = build_dashboard(
        &mut ledger_archived_only,
        &pricing,
        &cfg,
        &HashMap::new(),
        1,
        t2 + 60_000,
    )
    .unwrap();
    let cdx3 = &vm3.providers[1];
    assert!((cdx3.anti_nerf.inferred_full_week_usd.unwrap() - expected_full).abs() < 0.01);
    assert_eq!(cdx3.anti_nerf.status, AntiNerfStatus::Normal);
    assert!(cdx3.anti_nerf.delta_vs_baseline_pct.unwrap().abs() < 0.05);
    assert_eq!(
        cdx3.capacity.inferred_full_week_input_tokens,
        Some(8_000_000)
    );

    // Step 4: cold start with both 50% and 20% snapshots present before any active cycle archive
    // row exists — BOTH archive and live radar must anchor on the 50% peak ($16, Normal).
    let mut ledger_cold = Ledger::open_in_memory().unwrap();
    ledger_cold
        .upsert_weekly_cycle(&WeeklyCycleRecord {
            provider: ProviderId::Codex,
            bucket_id: "codex".into(),
            cycle_start_ms: prev_start,
            cycle_end_ms: prev_end,
            max_used_percent: 50.0,
            used_input_tokens: 4_000_000,
            used_total_tokens: Some(4_000_000),
            cache_hit_rate_pct: 0.0,
            used_cost_usd: cost_50,
            inferred_full_week_usd: Some(expected_full),
            inferred_full_week_input_tokens: Some(8_000_000),
            inferred_full_week_total_tokens: Some(8_000_000),
            updated_at_ms: prev_end - 60_000,
            window_mode: "fixed".into(),
            plan_tier: Some("plus".into()),
            ..Default::default()
        })
        .unwrap();
    ledger_cold
        .upsert_usage_events(std::slice::from_ref(&ev_cur))
        .unwrap();
    ledger_cold
        .upsert_quota_snapshots(&[
            QuotaSnapshot {
                id: "cold-peak-50".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(50.0),
                reset_at_ms: Some(cur_end),
                disabled: false,
                observed_at_ms: t1,
                source_path: None,
            },
            QuotaSnapshot {
                id: "cold-drop-20".into(),
                provider: ProviderId::Codex,
                bucket_id: "codex".into(),
                bucket_label: None,
                bucket_kind: QuotaBucketKind::Account,
                source_kind: QuotaSourceKind::Rollout,
                is_account_primary: true,
                plan_tier: Some("plus".into()),
                window_kind: WindowKind::Weekly,
                window_duration_mins: Some(10_080),
                used_percent: Some(20.0),
                reset_at_ms: Some(cur_end),
                disabled: false,
                observed_at_ms: t2,
                source_path: None,
            },
        ])
        .unwrap();
    let (vm4, _) = build_dashboard(
        &mut ledger_cold,
        &pricing,
        &cfg,
        &HashMap::new(),
        1,
        t2 + 60_000,
    )
    .unwrap();
    let cdx4 = &vm4.providers[1];
    assert!((cdx4.anti_nerf.inferred_full_week_usd.unwrap() - expected_full).abs() < 0.01);
    assert_eq!(cdx4.anti_nerf.status, AntiNerfStatus::Normal);
    assert_eq!(
        cdx4.capacity.inferred_full_week_input_tokens,
        Some(8_000_000)
    );
    let cold_saved = ledger_cold
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    let cold_cur = cold_saved
        .iter()
        .find(|c| c.cycle_start_ms == cur_start)
        .unwrap();
    assert!((cold_cur.max_used_percent - 50.0).abs() < 1e-6);
    assert!((cold_cur.inferred_full_week_usd.unwrap() - expected_full).abs() < 0.01);
}

fn calibration_snapshot(
    id: &str,
    observed_at_ms: i64,
    reset_at_ms: i64,
    used: f64,
) -> QuotaSnapshot {
    QuotaSnapshot {
        id: id.into(),
        provider: ProviderId::Codex,
        bucket_id: "codex".into(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("plus".into()),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        used_percent: Some(used),
        reset_at_ms: Some(reset_at_ms),
        disabled: false,
        observed_at_ms,
        source_path: None,
    }
}

fn calibration_request(id: &str, timestamp_ms: i64, input_tokens: u64) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "weekly-calibration".into(),
        session_title: None,
        timestamp_ms,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: input_tokens,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "weekly.jsonl".into(),
        source_line: 1,
    }
}

fn calibration_catalog(input_per_m: f64) -> PricingCatalog {
    let rate = ModelPriceOverride {
        input_per_m,
        ..Default::default()
    };
    PricingCatalog::load(None, &BTreeMap::from([("gpt-6.2-sol".into(), rate)])).unwrap()
}

#[test]
fn late_weekly_snapshot_excludes_requests_at_and_after_reset() {
    let reset = ts("2026-12-03T00:00:00Z");
    let late = reset + 60_000;
    let now = reset + 3 * 3_600_000;
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = calibration_catalog(4.0);

    for previously_archived in [false, true] {
        let mut ledger = Ledger::open_in_memory().unwrap();
        ledger
            .upsert_usage_events(&[
                calibration_request("before", reset - 7_200_000, 100_000),
                calibration_request("at-reset", reset, 60_000),
                calibration_request("after", reset + 30_000, 40_000),
            ])
            .unwrap();
        ledger
            .upsert_quota_snapshots(&[
                calibration_snapshot("old", reset - 3_600_000, reset, 50.0),
                calibration_snapshot("old-late", late, reset, 50.0),
                calibration_snapshot("new", now - 60_000, reset + WEEKLY_MS, 50.0),
            ])
            .unwrap();
        if previously_archived {
            ledger
                .upsert_weekly_cycle(&WeeklyCycleRecord {
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    plan_tier: Some("plus".into()),
                    window_mode: "fixed".into(),
                    cycle_start_ms: reset - WEEKLY_MS,
                    cycle_end_ms: reset,
                    updated_at_ms: late,
                    max_used_percent: 50.0,
                    used_input_tokens: 200_000,
                    used_total_tokens: Some(200_000),
                    requests: Some(3),
                    used_cost_usd: 0.8,
                    inferred_full_week_usd: Some(1.6),
                    inferred_full_week_input_tokens: Some(400_000),
                    ..Default::default()
                })
                .unwrap();
        }

        let (vm, _) =
            build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, now).unwrap();
        let codex = &vm.providers[1];
        assert_eq!(codex.windows.this_week.total_input_tokens, 100_000);
        assert_eq!(codex.anti_nerf.status, AntiNerfStatus::Normal);
        assert!(codex.anti_nerf.delta_vs_baseline_pct.unwrap().abs() < 1e-6);
        let cycles = ledger
            .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
            .unwrap();
        assert_eq!(cycles.len(), 2);
        assert_eq!(cycles[0].cycle_end_ms, reset);
        assert_eq!(cycles[0].used_input_tokens, 100_000);
        assert_eq!(cycles[0].requests, Some(1));
        assert_eq!(cycles[1].used_input_tokens, 100_000);
        assert_eq!(cycles[1].requests, Some(2));
    }
}

#[test]
fn archived_fixed_peak_is_repriced_from_retained_usage() {
    let cur_start = ts("2026-12-03T00:00:00Z");
    let peak_at = cur_start + 2 * 86_400_000;
    let now = peak_at + 3_600_000;
    let cur_reset = cur_start + WEEKLY_MS;
    let prev_snapshot = calibration_snapshot("old", cur_start - 3_600_000, cur_start, 50.0);
    let prev_request = calibration_request("old-request", cur_start - 7_200_000, 100_000);
    let peak_request = calibration_request("cur-peak-request", peak_at - 60_000, 100_000);
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;

    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger
        .upsert_quota_snapshots(&[
            prev_snapshot.clone(),
            calibration_snapshot("cur-peak", peak_at, cur_reset, 50.0),
        ])
        .unwrap();
    ledger
        .upsert_usage_events(&[prev_request.clone(), peak_request.clone()])
        .unwrap();
    build_dashboard(
        &mut ledger,
        &calibration_catalog(4.0),
        &cfg,
        &HashMap::new(),
        1,
        peak_at,
    )
    .unwrap();
    let saved = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(saved.len(), 2);

    for peak_usage_available in [true, false] {
        let mut recovered = Ledger::open_in_memory().unwrap();
        for cycle in &saved {
            recovered.upsert_weekly_cycle(cycle).unwrap();
        }
        recovered
            .upsert_quota_snapshots(&[
                prev_snapshot.clone(),
                calibration_snapshot("cur-drop", now - 60_000, cur_reset, 20.0),
            ])
            .unwrap();
        let request = if peak_usage_available {
            peak_request.clone()
        } else {
            calibration_request("after-peak", peak_at + 60_000, 100_000)
        };
        recovered
            .upsert_usage_events(&[prev_request.clone(), request])
            .unwrap();

        let (vm, _) = build_dashboard(
            &mut recovered,
            &calibration_catalog(8.0),
            &cfg,
            &HashMap::new(),
            2,
            now,
        )
        .unwrap();
        let codex = &vm.providers[1];
        let radar = &codex.anti_nerf;
        assert_eq!(
            codex.capacity.inferred_full_week_input_tokens,
            Some(200_000)
        );
        assert!((radar.baseline_4w_usd.unwrap() - 1.6).abs() < 1e-6);
        if peak_usage_available {
            assert_eq!(radar.status, AntiNerfStatus::Normal);
            assert!((radar.inferred_full_week_usd.unwrap() - 1.6).abs() < 1e-6);
            let current = radar
                .history_weeks
                .iter()
                .find(|cycle| cycle.is_current)
                .unwrap();
            assert!((current.used_cost_usd - 0.8).abs() < 1e-6);
            assert!((current.models[0].cost_usd - 0.8).abs() < 1e-6);

            build_dashboard(
                &mut recovered,
                &calibration_catalog(0.0),
                &cfg,
                &HashMap::new(),
                3,
                now,
            )
            .unwrap();
            let cycles = recovered
                .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
                .unwrap();
            assert!(cycles
                .iter()
                .all(|cycle| cycle.inferred_full_week_usd.is_none()));
        } else {
            assert_eq!(radar.status, AntiNerfStatus::Insufficient);
            assert_eq!(radar.inferred_full_week_usd, None);
        }
    }
}

#[test]
fn rolling_quota_drop_keeps_the_whole_peak_sample_in_the_archive() {
    let day = 86_400_000;
    let peak_at = ts("2026-12-04T00:00:00Z");
    let first = peak_at - 3_600_000;
    let drop_at = peak_at + day;
    let mut cfg = AppConfig::default();
    cfg.antigravity.enabled = false;
    let pricing = calibration_catalog(4.0);
    let mut ledger = Ledger::open_in_memory().unwrap();
    ledger
        .upsert_usage_events(&[calibration_request(
            "peak-usage",
            peak_at - 6 * day - day / 2,
            1_000_000,
        )])
        .unwrap();
    ledger
        .upsert_quota_snapshots(&[
            calibration_snapshot("first", first, first + WEEKLY_MS, 30.0),
            calibration_snapshot("peak", peak_at, peak_at + WEEKLY_MS, 50.0),
        ])
        .unwrap();
    build_dashboard(&mut ledger, &pricing, &cfg, &HashMap::new(), 1, peak_at).unwrap();
    let saved = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(saved.len(), 1);
    let peak = &saved[0];
    assert_eq!(peak.window_mode, "rolling");
    assert_eq!(peak.inferred_full_week_input_tokens, Some(2_000_000));

    ledger
        .upsert_usage_events(&[calibration_request("recent", drop_at - 60_000, 100_000)])
        .unwrap();
    for (revision, observation, used) in [(2, drop_at, 20.0), (3, drop_at + 60_000, 5.0)] {
        ledger
            .upsert_quota_snapshots(&[calibration_snapshot(
                &format!("drop-{revision}"),
                observation,
                observation + WEEKLY_MS,
                used,
            )])
            .unwrap();
        let (vm, _) = build_dashboard(
            &mut ledger,
            &pricing,
            &cfg,
            &HashMap::new(),
            revision,
            observation,
        )
        .unwrap();
        let codex = &vm.providers[1];
        assert_eq!(
            codex.weekly_quota.as_ref().unwrap().used_percent,
            Some(used)
        );
        assert_eq!(codex.windows.this_week.total_input_tokens, 100_000);
        assert_eq!(
            codex.anti_nerf.history_weeks[0].used_input_tokens,
            1_000_000
        );
    }

    // A lower sample computed before another writer saved the peak must also lose in SQLite.
    let mut delayed_write = peak.clone();
    delayed_write.max_used_percent = 5.0;
    delayed_write.used_input_tokens = 100_000;
    ledger.upsert_weekly_cycle(&delayed_write).unwrap();
    let after = ledger
        .load_weekly_cycles(ProviderId::Codex, Some("codex"), 10)
        .unwrap();
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(saved).unwrap()
    );
}
