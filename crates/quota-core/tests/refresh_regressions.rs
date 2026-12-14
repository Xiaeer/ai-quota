use std::fs;

use quota_core::config::AppConfig;
use quota_core::forecast::{FIVE_HOUR_MS, WEEKLY_MS};
use quota_core::ledger::Ledger;
use quota_core::model::{ProviderId, QuotaBucketKind, QuotaSnapshot, QuotaSourceKind, WindowKind};
use quota_core::providers::codex::CodexProvider;
use quota_core::providers::QuotaProvider;
use quota_core::watcher::QuotaEngine;
use serde_json::json;
use tempfile::tempdir;

mod common;
use common::ts;

fn rollout(home: &std::path::Path) -> std::path::PathBuf {
    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    sessions.join("rollout-2026-11-30-11111111-2222-3333-4444-555555555555.jsonl")
}

fn codex_event(when: &str, tokens: u64) -> String {
    codex_event_with_total(when, tokens, tokens)
}

fn codex_event_with_total(when: &str, tokens: u64, total: u64) -> String {
    let usage = json!({"input_tokens": tokens, "output_tokens": 100});
    let cumulative = json!({"input_tokens": total, "output_tokens": 100 * (total / tokens)});
    format!(
        "{}\n",
        json!({
            "timestamp": when, "type": "event_msg",
            "payload": {"type": "token_count", "model": "gpt-5.6-sol",
                "info": {"last_token_usage": usage, "total_token_usage": cumulative}}
        })
    )
}

fn engine(tmp: &std::path::Path, home: &std::path::Path, retention: u32) -> QuotaEngine {
    let mut config = AppConfig::default();
    config.antigravity.enabled = false;
    config.codex.codex_home = Some(home.into());
    config.usage_retention_days = retention;
    config.snapshot_retention_days = if retention == 15 { 8 } else { 14 };
    QuotaEngine::new(
        config,
        tmp.join("config.toml"),
        tmp.join("pricing.fetched.toml"),
        Ledger::open(&tmp.join("ledger.sqlite")).unwrap(),
    )
    .unwrap()
}

#[test]
fn partial_rollout_sleeps_until_completed_and_replays_late_duplicate_ordinals() {
    let temp = tempdir().unwrap();
    let path = rollout(temp.path());
    let mut provider = CodexProvider::with_home(temp.path().into());
    let mut ledger = Ledger::open_in_memory().unwrap();
    let when = "2026-12-01T09:00:00Z";
    let now = ts(when);
    let first = codex_event(when, 100);
    let next = codex_event_with_total(when, 100, 200);
    let mut content = first.clone() + next.trim_end();
    fs::write(&path, &content).unwrap();
    provider.collect_incremental(&mut ledger, now).unwrap();
    let key = format!(
        "cdx:{}:{}",
        provider.scope_key(),
        quota_core::providers::normalize_prefix_path(&path)
    );
    let checkpoint = || ledger.get_checkpoint(&key).unwrap().unwrap();
    assert_eq!(checkpoint().byte_offset, first.len() as u64);
    provider.collect_incremental(&mut ledger, now + 10).unwrap();
    assert_eq!(
        ledger.get_checkpoint(&key).unwrap().unwrap().updated_at_ms,
        now
    );
    for (i, line) in [
        "\n".to_owned(),
        codex_event_with_total("2026-12-01T09:00:01Z", 100, 300),
        codex_event_with_total(when, 100, 400),
    ]
    .into_iter()
    .enumerate()
    {
        content.push_str(&line);
        fs::write(&path, &content).unwrap();
        provider
            .collect_incremental(&mut ledger, now + 100 + i as i64)
            .unwrap();
    }
    let events = ledger.load_usage_events(None, None).unwrap();
    assert_eq!(events.len(), 4);
    assert!(events.iter().any(|event| event.id.ends_with("#3")));
    let cp = ledger.get_checkpoint(&key).unwrap().unwrap();
    let state: serde_json::Value = serde_json::from_str(&cp.parser_state_json.unwrap()).unwrap();
    assert_eq!(state["seen_identity_counts"].as_object().unwrap().len(), 1);
}

#[test]
fn changed_rollouts_skip_history_and_discover_unknown_files() {
    let tmp = tempdir().unwrap();
    let first = rollout(tmp.path());
    let second =
        first.with_file_name("rollout-2026-11-30-22222222-2222-3333-4444-555555555555.jsonl");
    let when = "2026-12-01T09:00:00Z";
    let now = ts(when);
    let mut ledger = Ledger::open_in_memory().unwrap();
    let mut provider = CodexProvider::with_home(tmp.path().to_owned());
    let event = codex_event(when, 100);
    fs::write(&first, &event).unwrap();
    fs::write(&second, &event).unwrap();
    let full = provider.collect_automatic(&mut ledger, now).unwrap();
    assert_eq!(full.diagnostics.files_scanned, 2);
    fs::write(
        &first,
        event.clone() + &codex_event_with_total(when, 100, 200),
    )
    .unwrap();

    let normalized = |path: &std::path::Path| {
        std::path::PathBuf::from(quota_core::providers::normalize_prefix_path(path))
    };
    let changed = provider
        .collect_changed(&mut ledger, now + 1, &[normalized(&first)])
        .unwrap();
    assert_eq!(changed.diagnostics.files_scanned, 1);
    assert_eq!(changed.events.len(), 1);
    let third =
        first.with_file_name("rollout-2026-11-30-33333333-2222-3333-4444-555555555555.jsonl");
    fs::write(&third, event).unwrap();
    let fresh = provider
        .collect_changed(&mut ledger, now + 2, &[normalized(&third)])
        .unwrap();
    assert_eq!(fresh.diagnostics.files_scanned, 3);
    assert_eq!(ledger.load_usage_events(None, None).unwrap().len(), 4);
}

#[test]
fn projection_keeps_all_time_sessions_across_historical_batches() {
    let tmp = tempdir().unwrap();
    let path = rollout(tmp.path());
    let mut records = String::new();
    let old = ts("2026-10-30T08:00:00Z");
    for index in 0..513 {
        let time = chrono::DateTime::from_timestamp_millis(old + index).unwrap();
        records.push_str(&codex_event_with_total(
            &time.to_rfc3339(),
            100,
            100 * (index as u64 + 1),
        ));
    }
    records.push_str(&codex_event_with_total("2026-12-01T08:59:59Z", 100, 51400));
    fs::write(path, records).unwrap();
    let mut engine = engine(tmp.path(), tmp.path(), 90);
    let (_, dashboard, _, _) = engine
        .refresh_once_at(false, ts("2026-12-01T09:00:00Z"))
        .unwrap();
    let provider = dashboard
        .providers
        .iter()
        .find(|p| p.provider == ProviderId::Codex)
        .unwrap();
    assert_eq!(provider.windows.all_time.requests, 514);
    assert_eq!(provider.windows.rolling_7d.requests, 1);
    assert_eq!(provider.sessions[0].requests, 514);
    assert_eq!(provider.sessions[0].first_at_ms, old);
    assert_eq!(provider.sources[0].sessions, 1);
    assert_eq!(provider.sources[0].requests, 514);
}

#[test]
fn retention_preserves_removed_logs_in_other_scopes_in_either_start_order() {
    for first_short_retention in [true, false] {
        let temp = tempdir().unwrap();
        let home_a = temp.path().join("a");
        let home_b = temp.path().join("b");
        let path = rollout(&home_a);
        fs::write(&path, codex_event("2026-11-01T09:00:00Z", 10_000)).unwrap();
        let now = ts("2026-12-01T09:00:00Z");
        let mut source = CodexProvider::with_home(home_a.clone());
        let scope = source.scope_key();
        let mut ledger = Ledger::open(&temp.path().join("ledger.sqlite")).unwrap();
        source.collect_incremental(&mut ledger, now).unwrap();
        ledger
            .upsert_quota_snapshots_scoped(
                &scope,
                &[QuotaSnapshot {
                    id: "fixture-old-quota".into(),
                    provider: ProviderId::Codex,
                    bucket_id: "codex".into(),
                    bucket_label: None,
                    bucket_kind: QuotaBucketKind::Account,
                    source_kind: QuotaSourceKind::Rollout,
                    is_account_primary: true,
                    plan_tier: Some("pro".into()),
                    window_kind: WindowKind::Weekly,
                    window_duration_mins: Some(10_080),
                    used_percent: Some(50.0),
                    reset_at_ms: None,
                    disabled: false,
                    observed_at_ms: now - 10 * 86_400_000,
                    source_path: None,
                }],
            )
            .unwrap();
        fs::remove_file(path).unwrap();
        let mut boots = [(&home_a, 90), (&home_b, 15)];
        if first_short_retention {
            boots.reverse();
        }
        for (home, days) in boots {
            let (_, vm, _, _) = engine(temp.path(), home, days)
                .refresh_once_at(true, now)
                .unwrap();
            let codex = vm
                .providers
                .iter()
                .find(|provider| provider.provider == ProviderId::Codex)
                .unwrap();
            assert_eq!(
                codex.windows.all_time.uncached_input_tokens,
                if days == 90 { 10_000 } else { 0 }
            );
        }
        assert_eq!(
            ledger
                .load_quota_snapshots_scoped(Some(ProviderId::Codex), Some(&scope), None)
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn forced_and_rotating_rechecks_detect_identical_file_metadata() {
    let temp = tempdir().unwrap();
    let path = rollout(temp.path());
    let now = ts("2026-12-01T09:00:00Z");
    let when = "2026-11-30T09:00:00Z";
    fs::write(&path, codex_event(when, 10_000)).unwrap();
    let original = fs::metadata(&path).unwrap();
    let mut engine = engine(temp.path(), temp.path(), 90);
    engine.refresh_once_at(true, now).unwrap();
    for (delta, force, tokens) in [(1, true, 20_000), (61_000, false, 30_000)] {
        fs::write(&path, codex_event(when, tokens)).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(original.modified().unwrap())
            .unwrap();
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(
            (meta.len(), meta.modified().unwrap()),
            (original.len(), original.modified().unwrap())
        );
        let (changed, vm, _, _) = engine.refresh_once_at(force, now + delta).unwrap();
        assert!(changed);
        let codex = vm
            .providers
            .iter()
            .find(|provider| provider.provider == ProviderId::Codex)
            .unwrap();
        assert_eq!(codex.windows.all_time.uncached_input_tokens, tokens);
    }
}

#[test]
fn rolling_usage_expires_with_no_file_activity_at_the_exact_boundary() {
    for period in [FIVE_HOUR_MS, WEEKLY_MS] {
        let temp = tempdir().unwrap();
        let path = rollout(temp.path());
        let when = "2026-11-24T09:00:00Z";
        fs::write(path, codex_event(when, 10_000)).unwrap();
        let boundary = ts(when) + period;
        let mut engine = engine(temp.path(), temp.path(), 90);
        let (_, before, _, _) = engine.refresh_once_at(true, boundary).unwrap();
        let (changed, after, _, _) = engine.refresh_once_at(false, boundary + 1).unwrap();
        let usage = |v: &quota_core::DashboardViewModel| {
            let windows = &v
                .providers
                .iter()
                .find(|provider| provider.provider == ProviderId::Codex)
                .unwrap()
                .windows;
            if period == FIVE_HOUR_MS {
                windows.five_hour.requests
            } else {
                windows.rolling_7d.requests
            }
        };
        assert_eq!(before.local_date, after.local_date);
        assert!(changed);
        assert_eq!(usage(&before), 1);
        assert_eq!(usage(&after), 0);
    }
}

#[test]
fn disabling_provider_hides_its_history_until_reenabled() {
    let temp = tempdir().unwrap();
    let path = rollout(temp.path());
    let when = "2026-11-24T09:00:00Z";
    fs::write(&path, codex_event(when, 10_000)).unwrap();
    let mut engine = engine(temp.path(), temp.path(), 90);
    let now = ts(when) + 1;
    let (_, dashboard, _, _) = engine.refresh_once_at(true, now).unwrap();
    assert_eq!(dashboard.providers[1].sessions.len(), 1);
    fs::remove_file(path).unwrap();

    let mut config = engine.config.clone();
    config.codex.enabled = false;
    engine.reload_config(config.clone(), false).unwrap();
    let (changed, dashboard, pill, _) = engine.refresh_once_at(false, now).unwrap();
    assert!(changed);
    let codex = &dashboard.providers[1];
    assert!(!codex.enabled);
    assert!(
        codex.sessions.is_empty()
            && codex.sessions_by_tokens.is_empty()
            && codex.sessions_by_time.is_empty()
    );
    assert_eq!(codex.windows.all_time.requests, 0);
    assert!(pill.providers.is_empty());

    config.codex.enabled = true;
    engine.reload_config(config, false).unwrap();
    let (_, dashboard, _, _) = engine.refresh_once_at(false, now).unwrap();
    assert_eq!(dashboard.providers[1].sessions.len(), 1);
    assert_eq!(dashboard.providers[1].windows.all_time.requests, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_hub_reloads_cached_pricing_and_retains_the_last_valid_catalog() {
    use quota_core::pricing::apply_fetched_pricing_preview;
    use quota_core::WatchHub;
    let temp = tempdir().unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    fs::write(rollout(temp.path()), codex_event(&now, 20_000)).unwrap();
    let mut scanner = engine(temp.path(), temp.path(), 90);
    scanner.config.codex.idle_rescan_seconds = 300;
    let path = scanner.fetched_pricing_path.clone();
    let hub = WatchHub::start(scanner).unwrap();
    let mut published = hub.subscribe_published();
    let first = hub.current_dashboard().unwrap();
    // Give the filesystem watcher time to register. The configured 300s idle
    // deadline is deliberately longer than the wait below.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let effective_date = chrono::Utc::now().date_naive();
    let fetched = r#"
schema_version = 1
catalog_date = "{fixture-date}"
[[models]]
id = "gpt-5.6-sol"
vendor = "OpenAI"
display_name = "GPT-5.6"
match_mode = "exact_or_dated"
[[models.periods]]
version = "updated-by-cli"
effective_from = "{fixture-date}T00:00:00Z"
input_per_m = 50.0
cache_read_per_m = 0.1
cache_write_per_m = 50.0
output_per_m = 3.0
"#
    .replace("{fixture-date}", &effective_date.to_string());
    apply_fetched_pricing_preview(&path, &fetched, "missing").unwrap();
    let updated = tokio::time::timeout(std::time::Duration::from_secs(14), async {
        loop {
            let latest = published.borrow_and_update().clone().unwrap();
            if latest.dashboard.pricing_revision > first.pricing_revision {
                break latest;
            }
            published.changed().await.unwrap();
        }
    })
    .await
    .expect("pricing change published by the watcher");
    assert_eq!(updated.dashboard.catalog_date, effective_date.to_string());
    assert_eq!(updated.pill.revision, updated.dashboard.revision);
    let total = |view: &quota_core::DashboardViewModel| {
        view.providers
            .iter()
            .find(|p| p.provider == ProviderId::Codex)
            .unwrap()
            .windows
            .all_time
            .total_cost_usd
    };
    assert!((total(&updated.dashboard) - 1.0003).abs() < 1e-8);
    fs::write(&path, "corrupt {").unwrap();
    let invalid = hub.force_refresh().unwrap();
    assert_eq!(total(&invalid), total(&updated.dashboard));
    assert!(invalid.pricing_warning.is_some());
    fs::write(&path, &fetched).unwrap();
    let recovered = hub.force_refresh().unwrap();
    assert!(recovered.pricing_warning.is_none());
    assert_eq!(total(&recovered), total(&updated.dashboard));
}

#[test]
fn damaged_price_layer_preserves_other_layers_at_startup_and_reload() {
    let temp = tempdir().unwrap();
    let fetched = temp.path().join("pricing.fetched.toml");
    let overrides = temp.path().join("pricing.override.toml");
    let price = r#"
[[models]]
id = "fixture-model"
display_name = "Fixture"
vendor = "Fixture"
[[models.periods]]
version = "fixture"
input_per_m = 2.0
cache_read_per_m = 0.0
cache_write_per_m = 0.0
output_per_m = 0.0
"#;
    let local = "[overrides.fixture-model]\ninputPerM = 3.0\n";
    let now = ts("2026-12-03T09:00:00Z");
    let current_price = |e: &QuotaEngine| {
        e.pricing
            .resolve("fixture-model", now, quota_core::ServiceTier::Standard)
            .unwrap()
            .input_per_m
    };

    fs::write(&fetched, price).unwrap();
    fs::write(&overrides, "broken = [").unwrap();
    let mut collector = engine(temp.path(), temp.path(), 90);
    assert_eq!(current_price(&collector), 2.0);
    assert!(collector
        .refresh_once_at(true, now)
        .unwrap()
        .1
        .pricing_warning
        .is_some());

    fs::write(&fetched, "broken = [").unwrap();
    fs::write(&overrides, local).unwrap();
    collector.reload_pricing().unwrap();
    assert_eq!(current_price(&collector), 3.0);
    assert_eq!(current_price(&engine(temp.path(), temp.path(), 90)), 3.0);

    fs::write(&overrides, "broken = [").unwrap();
    collector.reload_pricing().unwrap();
    assert_eq!(current_price(&collector), 3.0);
    fs::remove_file(overrides).unwrap();
    collector.reload_pricing().unwrap();
    assert_eq!(current_price(&collector), 2.0);
}

#[test]
fn configuration_load_normalizes_a_legacy_zero_web_port() {
    use quota_core::config::{load_config, save_config, DEFAULT_WEB_PORT};
    let temp = tempdir().unwrap();
    let path = temp.path().join("config.toml");
    fs::write(&path, "[webServer]\nenabled=true\nport=0\n").unwrap();
    let (mut config, _) = load_config(Some(&path)).unwrap();
    assert!(config.web_server.enabled);
    assert_eq!(config.web_server.port, DEFAULT_WEB_PORT);
    config.usd_to_cny = 6.82;
    save_config(&path, &config).unwrap();
    let (saved, _) = load_config(Some(&path)).unwrap();
    assert_eq!(saved.web_server.port, DEFAULT_WEB_PORT);
    assert_eq!(saved.usd_to_cny, 6.82);
}

#[test]
#[ignore = "Measuring a 50k-record data set. Run explicitly with --ignored --nocapture."]
fn measure_large_append_projection_and_config_io() {
    use quota_core::aggregator::build_dashboard_scoped;
    use quota_core::config::{load_config, save_config};
    use quota_core::pricing::PricingCatalog;
    use std::collections::HashMap;
    use std::io::{BufWriter, Write};
    use std::time::Instant;

    let temp = tempdir().unwrap();
    let path = rollout(temp.path());
    let now = ts("2026-12-01T09:00:00Z");
    let start = now - 60_000;
    let mut file = BufWriter::new(fs::File::create(&path).unwrap());
    for index in 0..50_000 {
        let time = chrono::DateTime::from_timestamp_millis(start + index).unwrap();
        file.write_all(
            codex_event_with_total(&time.to_rfc3339(), 1000, (index as u64 + 1) * 1000).as_bytes(),
        )
        .unwrap();
    }
    file.flush().unwrap();
    drop(file);
    let baseline_bytes = fs::metadata(&path).unwrap().len();
    let mut engine = engine(temp.path(), temp.path(), 90);
    engine.refresh_once_at(false, now).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(codex_event_with_total("2026-12-01T09:00:00Z", 1000, 50_001_000).as_bytes())
        .unwrap();
    drop(file);
    let start = Instant::now();
    let output = engine
        .codex_provider
        .collect_incremental(&mut engine.ledger, now + 1)
        .unwrap();
    let append = start.elapsed();
    assert_eq!(output.events.len(), 1);
    let scopes = HashMap::from([(ProviderId::Codex, engine.codex_provider.scope_key())]);
    let pricing = PricingCatalog::builtin_only();
    let start = Instant::now();
    let (dashboard, _) = build_dashboard_scoped(
        &mut engine.ledger,
        &pricing,
        &engine.config,
        &scopes,
        &HashMap::new(),
        2,
        now + 1,
    )
    .unwrap();
    let projection = start.elapsed();
    assert_eq!(
        dashboard
            .providers
            .iter()
            .find(|p| p.enabled)
            .unwrap()
            .windows
            .all_time
            .requests,
        50_001
    );
    let start = Instant::now();
    save_config(&engine.config_path, &engine.config).unwrap();
    let saved = start.elapsed();
    let start = Instant::now();
    let (restored, _) = load_config(Some(&engine.config_path)).unwrap();
    let loaded = start.elapsed();
    assert_eq!(restored, engine.config);
    println!("prefix_bytes={baseline_bytes} append={append:?} projection={projection:?} config_save={saved:?} config_load={loaded:?}");
}
