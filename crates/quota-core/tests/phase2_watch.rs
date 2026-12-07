use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use quota_core::forecast::{FIVE_HOUR_MS, WEEKLY_MS};
use quota_core::model::{ProviderId, QuotaBucketKind, QuotaSourceKind, WindowKind};
use quota_core::providers::QuotaProvider;
use quota_core::{AppConfig, Ledger, QuotaEngine, QuotaSnapshot, WatchHub};
use serde_json::json;
use tempfile::tempdir;

fn codex_config(home: &Path) -> AppConfig {
    let mut config = AppConfig::default();
    config.antigravity.enabled = false;
    config.codex.codex_home = Some(home.to_path_buf());
    config.codex.idle_rescan_seconds = 300;
    config
}

fn open_engine(root: &Path, config: AppConfig) -> QuotaEngine {
    QuotaEngine::new(
        config,
        root.join("config.toml"),
        root.join("pricing.fetched.toml"),
        Ledger::open(&root.join("ledger.sqlite")).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn initial_and_manual_alerts_are_queued_and_rolling_cooldown_survives_restart() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut config = codex_config(&root.join("codex"));
    config.alerts.enabled = true;
    config.alerts.low_quota_threshold_pct = 15.0;
    config.alerts.notify_early_exhaustion = false;
    config.alerts.notify_throttle = false;
    let now = Utc::now().timestamp_millis();
    let fixed = QuotaSnapshot {
        id: "fixture-5h".to_owned(),
        provider: ProviderId::Codex,
        bucket_id: "codex".to_owned(),
        bucket_label: None,
        bucket_kind: QuotaBucketKind::Account,
        source_kind: QuotaSourceKind::Rollout,
        is_account_primary: true,
        plan_tier: Some("pro".to_owned()),
        window_kind: WindowKind::FiveHour,
        window_duration_mins: Some(300),
        used_percent: Some(95.0),
        reset_at_ms: Some(now + FIVE_HOUR_MS - 60_000),
        disabled: false,
        observed_at_ms: now - 1_000,
        source_path: None,
    };
    let weekly = |id, lag| QuotaSnapshot {
        id: format!("fixture-week-{id}"),
        window_kind: WindowKind::Weekly,
        window_duration_mins: Some(10_080),
        reset_at_ms: Some(now - lag + WEEKLY_MS),
        observed_at_ms: now - lag,
        ..fixed.clone()
    };
    let mut engine = open_engine(root, config.clone());
    let scope = engine.codex_provider.scope_key();
    engine
        .ledger
        .upsert_quota_snapshots_scoped(
            &scope,
            &[
                fixed.clone(),
                weekly(1, 210_000),
                weekly(2, 130_000),
                weekly(3, 1_000),
            ],
        )
        .unwrap();

    let hub = WatchHub::start_deferred(engine).unwrap();
    let mut snapshots = hub.subscribe_pill();
    let mut alerts = hub.take_alerts().unwrap();
    assert!(alerts.try_recv().is_err());
    assert!(snapshots.try_recv().is_err());
    hub.trigger_force_refresh();
    tokio::time::timeout(Duration::from_secs(5), snapshots.recv())
        .await
        .expect("first background snapshot")
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), alerts.recv())
        .await
        .expect("first background alert")
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(5), alerts.recv())
        .await
        .expect("second background alert")
        .unwrap();
    assert_ne!(first.dedup_key, second.dedup_key);
    assert!(alerts.try_recv().is_err());
    hub.finish_alert(&first, false).unwrap();
    hub.finish_alert(&second, true).unwrap();

    hub.force_refresh().unwrap();
    let retry = alerts.try_recv().unwrap();
    assert_eq!(retry.dedup_key, first.dedup_key);
    hub.finish_alert(&retry, true).unwrap();

    {
        let mut ledger = Ledger::open(&root.join("ledger.sqlite")).unwrap();
        ledger
            .upsert_quota_snapshots_scoped(&scope, &[weekly(4, 100)])
            .unwrap();
    }
    let updated = hub.force_refresh().unwrap();
    let week = updated
        .providers
        .iter()
        .find(|p| p.provider == ProviderId::Codex)
        .unwrap()
        .weekly_quota
        .as_ref()
        .unwrap();
    assert_eq!(week.window_mode, "rolling");
    assert_eq!(week.reset_at_ms, Some(now - 100 + WEEKLY_MS));
    assert!(alerts.try_recv().is_err());

    let restarted = WatchHub::start(open_engine(root, config)).unwrap();
    assert!(restarted.take_alerts().unwrap().try_recv().is_err());
    drop((restarted, hub));
    tokio::task::yield_now().await;
}

#[tokio::test]
async fn new_codex_root_is_watched_after_config_reload() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let old_home = root.join("old-codex");
    let new_home = root.join("new-codex");
    fs::create_dir(&old_home).unwrap();
    fs::create_dir(&new_home).unwrap();
    let hub = WatchHub::start(open_engine(root, codex_config(&old_home))).unwrap();
    let mut updates = hub.subscribe_dashboard();
    hub.reload_config(codex_config(&new_home)).unwrap();

    let ts = Utc::now().to_rfc3339();
    let records = [
        json!({"timestamp": ts, "type":"turn_context", "payload":{"turn_id":"local", "model":"gpt-6.2-sol"}}),
        json!({"timestamp": ts, "type":"event_msg", "payload":{"type":"token_count", "info":{
            "last_token_usage":{"input_tokens":1200,"output_tokens":50}
        }}}),
    ];
    let logs = new_home.join("sessions");
    let rollout = logs.join("rollout-2026-11-30-11111111-2222-3333-4444-555555555555.jsonl");
    let body = records
        .iter()
        .map(|record| format!("{record}\n"))
        .collect::<String>();
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut flush = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = flush.tick() => {
                    // Repeat the same input until the OS watcher has installed the new roots.
                    fs::create_dir_all(&logs).unwrap();
                    fs::write(&rollout, &body).unwrap();
                }
                update = updates.recv() => {
                    let view = update.unwrap();
                    let codex = view.providers.iter().find(|p| p.provider == ProviderId::Codex).unwrap();
                    if codex.windows.rolling_7d.total_input_tokens == 1200 {
                        break;
                    }
                }
            }
        }
    }).await.expect("new root should broadcast before the 300s idle scan");
    drop(hub);
    tokio::task::yield_now().await;
}
