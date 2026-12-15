use std::collections::{HashMap, HashSet};
use std::path::{self, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc, watch};

use crate::aggregator::{
    archive_completed_cycles_before_prune, local_date_at, project_dashboard, ProviderRefresh,
};
use crate::alerts::{AlertEngine, ALERT_RETENTION_MS};
use crate::config::{
    default_config_path, default_fetched_pricing_path, default_ledger_path, load_config,
    save_config_changes, AppConfig, CodexConfig, DesktopConfig, WebServerConfig,
};
use crate::forecast::SNAPSHOT_FRESHNESS_MS;
use crate::ledger::{Ledger, ScanScope};
use crate::model::{
    AlertEvent, DashboardViewModel, ForecastStatus, FreshnessState, PillSnapshot,
    ProviderDiagnostics, ProviderId, ProviderView, QuotaCardView, SessionRequestsPage,
    SessionRequestsQuery,
};
use crate::pricing::{
    preview_official_pricing_update, write_fetched_pricing, PricingCatalog, PricingInputs,
};
use crate::providers::antigravity::AntigravityProvider;
use crate::providers::codex::{cleanup_abandoned_logs_copies, CodexProvider};
use crate::providers::{normalize_prefix_path, normalize_scope_path, QuotaProvider};

pub const WATCH_DEBOUNCE_MS: u64 = 750;
pub const MIN_AUTO_REFRESH_GAP_MS: u64 = 5_000;
const OFFLINE_BUDGET_REFRESH_MS: i64 = 60_000;

// Rebuilding the view after a settings change does not require rehashing
// every historical transcript. Only explicit verification pays that cost.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshMode {
    Automatic,
    Incremental,
    Rebuild,
    Verify,
}

pub struct QuotaEngine {
    pub config: AppConfig,
    pub config_path: PathBuf,
    pub fetched_pricing_path: PathBuf,
    pub pricing: PricingCatalog,
    pricing_inputs: PricingInputs,
    pricing_warning: Option<String>,
    pricing_revision: u64,
    pub ledger: Ledger,
    pub agy_provider: AntigravityProvider,
    pub codex_provider: CodexProvider,
    pub alert_engine: AlertEngine,
    pub diagnostics: HashMap<ProviderId, ProviderDiagnostics>,
    pub revision: u64,
    pub latest_dashboard: Option<Arc<DashboardViewModel>>,
    pub latest_pill: Option<Arc<PillSnapshot>>,
    data_generations: HashMap<ProviderId, i64>,
    provider_refresh: HashMap<ProviderId, ProviderRefresh>,
}

impl QuotaEngine {
    pub fn open_default() -> Result<Self> {
        let (config, config_path) = load_config(None)?;
        let ledger = Ledger::open(&default_ledger_path())?;
        let fetched_pricing_path = default_fetched_pricing_path();
        Self::new(config, config_path, fetched_pricing_path, ledger)
    }

    pub fn new(
        config: AppConfig,
        config_path: PathBuf,
        fetched_pricing_path: PathBuf,
        ledger: Ledger,
    ) -> Result<Self> {
        if let Err(error) = cleanup_abandoned_logs_copies() {
            eprintln!("Codex 临时副本回收失败: {error:#}");
        }
        let (pricing_inputs, pricing_warning) =
            PricingInputs::default().read_available(&fetched_pricing_path);
        let pricing = pricing_inputs.catalog(&config.pricing.overrides)?;
        let agy_provider = AntigravityProvider::from_config(&config.antigravity);
        let codex_provider = CodexProvider::from_config(&config.codex);
        let mut engine = Self {
            config,
            config_path,
            fetched_pricing_path,
            pricing,
            pricing_inputs,
            pricing_warning,
            pricing_revision: 0,
            ledger,
            agy_provider,
            codex_provider,
            alert_engine: AlertEngine::default(),
            diagnostics: HashMap::new(),
            revision: 0,
            latest_dashboard: None,
            latest_pill: None,
            data_generations: HashMap::new(),
            provider_refresh: HashMap::new(),
        };
        engine.adopt_legacy_scopes();
        Ok(engine)
    }

    fn adopt_legacy_scopes(&mut self) {
        if self.config.antigravity.enabled {
            let is_default_agy = self.config.antigravity.cli_dir.is_none()
                && self.config.antigravity.app_dir.is_none()
                && self.config.antigravity.extra_dirs.is_empty()
                && self.config.antigravity.live_file.is_none();
            let _ = self.ledger.adopt_legacy_default_scope(
                ProviderId::Antigravity,
                &self.agy_provider.scope_key(),
                &self.agy_provider.root_paths(),
                is_default_agy,
            );
        }
        if self.config.codex.enabled {
            let default_codex_home = CodexConfig::default().resolved_codex_home();
            let is_default_cdx = self.config.codex.codex_home.is_none()
                || normalize_scope_path(self.codex_provider.codex_home())
                    == normalize_scope_path(&default_codex_home);
            let _ = self.ledger.adopt_legacy_default_scope(
                ProviderId::Codex,
                &self.codex_provider.scope_key(),
                &[self.codex_provider.codex_home().to_path_buf()],
                is_default_cdx,
            );
        }
    }

    pub fn watch_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if self.config.antigravity.enabled {
            paths.extend(self.agy_provider.watch_paths());
        }
        if self.config.codex.enabled {
            paths.extend(self.codex_provider.watch_paths());
        }
        paths.extend(PricingInputs::paths(&self.fetched_pricing_path));
        paths
    }

    pub fn reload_config(&mut self, new_cfg: AppConfig, persist: bool) -> Result<()> {
        let pricing = if self.config.pricing != new_cfg.pricing {
            Some(self.pricing_inputs.catalog(&new_cfg.pricing.overrides)?)
        } else {
            None
        };
        if persist {
            save_config_changes(&self.config_path, &self.config, &new_cfg)?;
        }
        if let Some(pricing) = pricing {
            self.pricing = pricing;
            self.pricing_revision += 1;
        }
        let agy_changed = self.config.antigravity != new_cfg.antigravity;
        let codex_changed = self.config.codex != new_cfg.codex;
        if agy_changed {
            self.agy_provider = AntigravityProvider::from_config(&new_cfg.antigravity);
        }
        if codex_changed {
            self.codex_provider = CodexProvider::from_config(&new_cfg.codex);
        }
        if self.config != new_cfg {
            self.provider_refresh.clear();
        }
        self.config = new_cfg;
        if agy_changed || codex_changed {
            self.adopt_legacy_scopes();
        }
        Ok(())
    }

    pub fn reload_pricing(&mut self) -> Result<()> {
        let (inputs, warning) = self
            .pricing_inputs
            .read_available(&self.fetched_pricing_path);
        if inputs != self.pricing_inputs {
            let catalog = inputs.catalog(&self.config.pricing.overrides)?;
            self.pricing = catalog;
            self.pricing_inputs = inputs;
            self.pricing_revision += 1;
        }
        self.pricing_warning = warning;
        Ok(())
    }

    fn refresh_pricing(&mut self) -> bool {
        let previous_revision = self.pricing_revision;
        let previous_warning = self.pricing_warning.take();
        if let Err(err) = self.reload_pricing() {
            self.pricing_warning = Some(pricing_load_warning(&err));
        }
        self.pricing_revision != previous_revision || self.pricing_warning != previous_warning
    }

    /// Runs an incremental collection pass across enabled providers and rebuilds ViewModels.
    /// Returns `(changed, dashboard, pill, new_alerts)`.
    pub fn refresh_once(
        &mut self,
        force_rebuild: bool,
    ) -> Result<(bool, DashboardViewModel, PillSnapshot, Vec<AlertEvent>)> {
        let now_ms = Utc::now().timestamp_millis();
        self.refresh_once_at(force_rebuild, now_ms)
    }

    /// Deterministic clock entry point for incremental refresh + time-boundary transitions.
    /// Even when source files/DBs have zero changes, crossing staleness (`+5m`), reset expiry,
    /// TPS staleness, forecast expiry, or local day rollover forces a ViewModel rebuild.
    pub fn refresh_once_at(
        &mut self,
        force_rebuild: bool,
        now_ms: i64,
    ) -> Result<(bool, DashboardViewModel, PillSnapshot, Vec<AlertEvent>)> {
        let mode = if force_rebuild {
            RefreshMode::Verify
        } else {
            RefreshMode::Incremental
        };
        let (changed, alerts) = self.refresh_inner(mode, now_ms)?;
        let vm = self
            .latest_dashboard
            .as_deref()
            .expect("refreshed dashboard");
        let pill = self.latest_pill.as_deref().expect("refreshed pill");
        Ok((changed, vm.clone(), pill.clone(), alerts))
    }

    fn refresh_inner(&mut self, mode: RefreshMode, now_ms: i64) -> Result<(bool, Vec<AlertEvent>)> {
        self.refresh_sources(mode, now_ms, None)
    }

    fn refresh_sources(
        &mut self,
        mode: RefreshMode,
        now_ms: i64,
        dirty: Option<&[PathBuf]>,
    ) -> Result<(bool, Vec<AlertEvent>)> {
        let automatic = mode == RefreshMode::Automatic;
        let force_rebuild = matches!(mode, RefreshMode::Verify | RefreshMode::Rebuild);
        let pricing_changed = dirty.is_none_or(|paths| {
            PricingInputs::paths(&self.fetched_pricing_path)
                .iter()
                .any(|path| paths.contains(&PathBuf::from(normalize_prefix_path(path))))
        }) && self.refresh_pricing();
        let rebuild_all = force_rebuild || pricing_changed || self.dashboard_invalidated(now_ms);
        let mut any_changed = rebuild_all || self.provider_refresh_due(now_ms);
        let scopes = self.scopes();
        let mut active = Vec::new();

        for (provider, enabled, collector) in [
            (
                ProviderId::Antigravity,
                self.config.antigravity.enabled,
                &mut self.agy_provider as &mut dyn QuotaProvider,
            ),
            (
                ProviderId::Codex,
                self.config.codex.enabled,
                &mut self.codex_provider as &mut dyn QuotaProvider,
            ),
        ] {
            if !enabled {
                continue;
            }
            active.push(ScanScope {
                provider,
                key: &scopes[&provider],
            });
            let out = if mode == RefreshMode::Verify {
                collector.verify_and_collect(&mut self.ledger, now_ms)?
            } else if let Some(paths) = dirty {
                collector.collect_changed(&mut self.ledger, now_ms, paths)?
            } else if automatic {
                collector.collect_automatic(&mut self.ledger, now_ms)?
            } else {
                collector.collect_incremental(&mut self.ledger, now_ms)?
            };
            let diagnostics_changed = self.diagnostics.get(&provider).is_none_or(|previous| {
                previous.statusline_state != out.diagnostics.statusline_state
                    || previous.warnings != out.diagnostics.warnings
            });
            any_changed |= out.changed || diagnostics_changed;
            self.diagnostics.insert(provider, out.diagnostics);
        }

        let current_generations = self.read_generations(&active)?;
        if any_changed || current_generations != self.data_generations {
            // Only acquire a write lock when something actually expired.
            // An indexed check also catches newly imported old rows immediately.
            let mut expired = Vec::new();
            for &scope in &active {
                if !self.ledger.has_expired(
                    scope,
                    now_ms,
                    self.config.usage_retention_days,
                    self.config.snapshot_retention_days,
                )? {
                    continue;
                }
                expired.push(scope);
                archive_completed_cycles_before_prune(
                    &mut self.ledger,
                    &self.pricing,
                    &self.config,
                    scope.provider,
                    scope.key,
                    now_ms,
                )?;
            }
            self.ledger.prune_scopes(
                expired,
                now_ms,
                self.config.usage_retention_days,
                self.config.snapshot_retention_days,
            )?;
            // Record the input generation before reading the dashboard so a concurrent
            // commit is detectable at the next refresh even if it advanced the file cursors.
            let input_generations = self.read_generations(&active)?;
            // A rolling deadline belongs to one provider. Only reuse a provider's
            // view and window inputs together, after checking the post-prune generation.
            let mut reusable = Vec::new();
            if automatic && !rebuild_all {
                if let Some(previous) = &self.latest_dashboard {
                    for view in &previous.providers {
                        let Some(state) = self.provider_refresh.get(&view.provider) else {
                            continue;
                        };
                        let Some(generation) = input_generations.get(&view.provider) else {
                            continue;
                        };
                        if self.data_generations.get(&view.provider) == Some(generation)
                            && !provider_needs_rebuild(view, state, now_ms)
                        {
                            reusable.push((view, state));
                        }
                    }
                }
            }
            let projection = project_dashboard(
                &self.ledger,
                &self.pricing,
                &self.config,
                &scopes,
                &self.diagnostics,
                self.revision.saturating_add(1),
                now_ms,
                &reusable,
            )?;
            projection.persist_archives(&mut self.ledger)?;
            self.data_generations = input_generations;
            self.provider_refresh = projection.refresh;
            let mut vm = projection.dashboard;
            vm.pricing_revision = self.pricing_revision;
            vm.pricing_warning.clone_from(&self.pricing_warning);
            let pill = projection.pill;
            let alerts = self.install_snapshot(vm, pill, &scopes);
            Ok((true, alerts))
        } else {
            Ok((false, Vec::new()))
        }
    }

    fn read_generations(&self, scopes: &[ScanScope<'_>]) -> Result<HashMap<ProviderId, i64>> {
        scopes
            .iter()
            .map(|&scope| {
                let version = self.ledger.scan_version(scope)?;
                Ok((scope.provider, version.data_generation))
            })
            .collect()
    }

    fn snapshot_needs_refresh(&self, now_ms: i64) -> bool {
        self.dashboard_invalidated(now_ms) || self.provider_refresh_due(now_ms)
    }

    fn dashboard_invalidated(&self, now_ms: i64) -> bool {
        self.latest_dashboard.as_ref().is_none_or(|vm| {
            vm.pricing_revision != self.pricing_revision
                || now_ms < vm.generated_at_ms
                || local_date_at(vm.generated_at_ms) != local_date_at(now_ms)
        })
    }

    fn next_rolling_expiry_ms(&self) -> Option<i64> {
        self.provider_refresh
            .values()
            .filter_map(ProviderRefresh::next_expiry_ms)
            .min()
    }

    fn provider_refresh_due(&self, now_ms: i64) -> bool {
        self.next_rolling_expiry_ms()
            .is_some_and(|expiry| expiry <= now_ms)
            || self.latest_dashboard.as_ref().is_some_and(|vm| {
                vm.providers.iter().filter(|view| view.enabled).any(|view| {
                    self.provider_refresh
                        .get(&view.provider)
                        .is_none_or(|state| provider_needs_rebuild(view, state, now_ms))
                })
            })
    }

    fn scopes(&self) -> HashMap<ProviderId, String> {
        HashMap::from([
            (ProviderId::Antigravity, self.agy_provider.scope_key()),
            (ProviderId::Codex, self.codex_provider.scope_key()),
        ])
    }

    fn install_snapshot(
        &mut self,
        vm: DashboardViewModel,
        pill: PillSnapshot,
        scopes: &HashMap<ProviderId, String>,
    ) -> Vec<AlertEvent> {
        self.revision = vm.revision;
        let alerts = self
            .alert_engine
            .evaluate_scoped(&vm, &self.config.alerts, scopes);
        self.latest_dashboard = Some(Arc::new(vm));
        self.latest_pill = Some(Arc::new(pill));
        alerts
    }
}

fn pricing_load_warning(error: &anyhow::Error) -> String {
    format!("价格文件更新未生效，沿用可用价格。{error:#}")
}

fn card_time_state_drifted(card: &QuotaCardView, now_ms: i64) -> bool {
    if card.is_estimated {
        return card
            .reset_at_ms
            .is_some_and(|r| r > 86_400_000 && r <= now_ms);
    }
    if card.freshness != FreshnessState::Expired
        && card
            .reset_at_ms
            .is_some_and(|r| r > 86_400_000 && r <= now_ms)
    {
        return true;
    }
    if card.freshness == FreshnessState::Live
        && card
            .observed_at_ms
            .is_some_and(|obs| now_ms - obs > SNAPSHOT_FRESHNESS_MS)
    {
        return true;
    }
    if card.forecast.status == ForecastStatus::Estimated
        && card
            .forecast
            .estimated_exhausted_at_ms
            .is_some_and(|ex| ex <= now_ms)
    {
        return true;
    }
    card.forecast
        .last_estimate
        .as_ref()
        .is_some_and(|estimate| estimate.estimated_exhausted_at_ms <= now_ms)
}

fn provider_needs_rebuild(view: &ProviderView, state: &ProviderRefresh, now_ms: i64) -> bool {
    let elapsed = now_ms - state.projected_at_ms;
    state.rebuild_at_ms.is_some_and(|at| at <= now_ms)
        || view.five_hour_quota.as_ref().is_some_and(|card| {
            card_time_state_drifted(card, now_ms)
                || (card.is_estimated && elapsed >= OFFLINE_BUDGET_REFRESH_MS)
        })
        || view.weekly_quota.as_ref().is_some_and(|card| {
            card_time_state_drifted(card, now_ms)
                || (card.window_mode == "rolling" && elapsed >= SNAPSHOT_FRESHNESS_MS)
        })
        || view
            .secondary_buckets
            .iter()
            .any(|card| card_time_state_drifted(card, now_ms))
        || std::iter::once(&view.anti_throttle)
            .chain(&view.tps_by_model_tier)
            .any(|series| {
                !series.last_tps_is_stale
                    && series
                        .last_tps_at_ms
                        .is_some_and(|ts| now_ms - ts > SNAPSHOT_FRESHNESS_MS)
            })
}

#[derive(Clone, PartialEq)]
struct WatchSchedule {
    paths: Vec<PathBuf>,
    idle: Duration,
}

impl WatchSchedule {
    fn from_engine(engine: &QuotaEngine) -> Self {
        Self {
            paths: engine
                .watch_paths()
                .iter()
                .map(|path| PathBuf::from(normalize_prefix_path(path)))
                .collect(),
            idle: Duration::from_secs(engine.config.codex.idle_rescan_seconds.clamp(10, 300)),
        }
    }

    fn record(&self, event: &Event, pending: &mut PendingPaths) -> bool {
        if event.kind.is_access() {
            return false;
        }
        if event.need_rescan() || event.paths.is_empty() {
            pending.full = true;
            return true;
        }
        let mut matched = false;
        for path in &event.paths {
            let path = PathBuf::from(normalize_prefix_path(path));
            if self
                .paths
                .iter()
                .any(|root| path.starts_with(root) || root.starts_with(&path))
            {
                matched = true;
                if pending.paths.len() >= 256
                    || !event.kind.is_modify()
                    || matches!(
                        event.kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                    )
                {
                    pending.full = true;
                } else if !pending.full {
                    pending.paths.insert(path);
                }
            }
        }
        matched
    }

    fn targets(&self) -> HashMap<PathBuf, RecursiveMode> {
        let mut targets = HashMap::new();
        for path in &self.paths {
            let Ok(path) = path::absolute(path) else {
                continue;
            };
            if let Some(parent) = path.ancestors().find(|parent| parent.is_dir()) {
                let mode = if parent == path {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                let target = targets.entry(parent.to_path_buf()).or_insert(mode);
                if mode == RecursiveMode::Recursive {
                    *target = mode;
                }
            }
        }
        targets
    }
}

#[derive(Clone)]
struct Updates {
    deadline_changed: Arc<tokio::sync::Notify>,
    deferred_logs_ms: Arc<AtomicI64>,
    dashboard: broadcast::Sender<DashboardViewModel>,
    pill: broadcast::Sender<PillSnapshot>,
    published: watch::Sender<Option<Arc<PublishedSnapshots>>>,
    alerts: mpsc::UnboundedSender<AlertEvent>,
}

pub struct PublishedSnapshots {
    pub dashboard: Arc<DashboardViewModel>,
    pub pill: Arc<PillSnapshot>,
    next_rolling_expiry_ms: Option<i64>,
}

impl Updates {
    fn refresh(&self, engine: &mut QuotaEngine, mode: RefreshMode, now_ms: i64) -> Result<bool> {
        self.refresh_sources(engine, mode, now_ms, None)
    }

    fn refresh_sources(
        &self,
        engine: &mut QuotaEngine,
        mode: RefreshMode,
        now_ms: i64,
        paths: Option<&[PathBuf]>,
    ) -> Result<bool> {
        let (changed, alerts) = engine.refresh_sources(mode, now_ms, paths)?;
        let deadline = engine
            .codex_provider
            .deferred_logs_ms
            .filter(|_| engine.config.codex.enabled)
            .unwrap_or(i64::MAX);
        if self.deferred_logs_ms.swap(deadline, Ordering::Relaxed) != deadline {
            self.deadline_changed.notify_one();
        }
        if changed {
            self.publish(engine);
            self.deliver_alerts(engine, alerts);
        }
        Ok(changed)
    }

    fn publish(&self, engine: &QuotaEngine) {
        let dashboard = engine
            .latest_dashboard
            .as_ref()
            .expect("refreshed dashboard");
        let pill = engine.latest_pill.as_ref().expect("refreshed pill");
        self.published
            .send_replace(Some(Arc::new(PublishedSnapshots {
                dashboard: Arc::clone(dashboard),
                pill: Arc::clone(pill),
                next_rolling_expiry_ms: engine.next_rolling_expiry_ms(),
            })));
        self.deadline_changed.notify_one();
        // Native GPUI and WebUI share the watch snapshot. Only legacy broadcast
        // clients need owned copies.
        if self.dashboard.receiver_count() > 0 {
            let _ = self.dashboard.send((**dashboard).clone());
        }
        if self.pill.receiver_count() > 0 {
            let _ = self.pill.send((**pill).clone());
        }
    }

    fn deliver_alerts(&self, engine: &mut QuotaEngine, alerts: Vec<AlertEvent>) {
        for alert in alerts {
            if let Err(err) = self.alerts.send(alert) {
                engine.alert_engine.release(&err.0);
            }
        }
    }
}

#[derive(Clone)]
pub struct WatchHub {
    engine: Arc<Mutex<QuotaEngine>>,
    updates: Updates,
    alerts: Arc<Mutex<Option<mpsc::UnboundedReceiver<AlertEvent>>>>,
    force_tx: mpsc::Sender<RefreshMode>,
    schedule_tx: watch::Sender<WatchSchedule>,
}

impl WatchHub {
    pub fn start(engine: QuotaEngine) -> Result<Self> {
        Self::start_with_scan(engine, true)
    }

    /// Starts watching without a synchronous scan. A desktop host can register its
    /// receivers and create the tray before requesting the first refresh.
    pub fn start_deferred(engine: QuotaEngine) -> Result<Self> {
        Self::start_with_scan(engine, false)
    }

    fn start_with_scan(mut engine: QuotaEngine, scan_now: bool) -> Result<Self> {
        engine.ledger.configure_watcher_cache()?;
        let now_ms = Utc::now().timestamp_millis();
        engine.alert_engine = AlertEngine::with_deliveries(
            engine
                .ledger
                .load_alert_deliveries(now_ms - ALERT_RETENTION_MS)?,
        );
        let (dashboard, _) = broadcast::channel(16);
        let (pill, _) = broadcast::channel(32);
        let (published, _) = watch::channel(None);
        let (alerts, alert_rx) = mpsc::unbounded_channel();
        let updates = Updates {
            deadline_changed: Arc::default(),
            deferred_logs_ms: Arc::new(AtomicI64::new(i64::MAX)),
            dashboard,
            pill,
            published,
            alerts,
        };
        // The receiver already exists, so initial alerts remain queued until the desktop is ready.
        if scan_now {
            if let Err(err) = updates.refresh(&mut engine, RefreshMode::Rebuild, now_ms) {
                eprintln!("首次本地扫描失败: {err:#}");
            }
        }

        let (force_tx, force_rx) = mpsc::channel(1);
        let (schedule_tx, schedule_rx) = watch::channel(WatchSchedule::from_engine(&engine));
        let engine = Arc::new(Mutex::new(engine));
        tokio::spawn(watch_sources(
            Arc::clone(&engine),
            updates.clone(),
            force_rx,
            schedule_rx,
        ));
        Ok(Self {
            engine,
            updates,
            alerts: Arc::new(Mutex::new(Some(alert_rx))),
            force_tx,
            schedule_tx,
        })
    }

    fn lock_engine(&self) -> Result<std::sync::MutexGuard<'_, QuotaEngine>> {
        self.engine
            .lock()
            .map_err(|_| anyhow::anyhow!("本地账本锁不可用"))
    }

    pub fn subscribe_dashboard(&self) -> broadcast::Receiver<DashboardViewModel> {
        self.updates.dashboard.subscribe()
    }

    pub fn subscribe_pill(&self) -> broadcast::Receiver<PillSnapshot> {
        self.updates.pill.subscribe()
    }

    pub fn published(&self) -> Option<Arc<PublishedSnapshots>> {
        self.updates.published.borrow().clone()
    }

    pub fn subscribe_published(&self) -> watch::Receiver<Option<Arc<PublishedSnapshots>>> {
        self.updates.published.subscribe()
    }

    pub fn take_alerts(&self) -> Option<mpsc::UnboundedReceiver<AlertEvent>> {
        self.alerts.lock().ok()?.take()
    }

    pub fn finish_alert(&self, alert: &AlertEvent, delivered: bool) -> Result<()> {
        let mut engine = self.lock_engine()?;
        if delivered {
            engine.ledger.record_alert_delivery(
                &alert.dedup_key,
                alert.created_at_ms,
                Utc::now().timestamp_millis() - ALERT_RETENTION_MS,
            )?;
        } else {
            engine.alert_engine.release(alert);
        }
        Ok(())
    }

    pub fn config_and_pricing(&self) -> Result<(AppConfig, PricingCatalog)> {
        let engine = self.lock_engine()?;
        Ok((engine.config.clone(), engine.pricing.clone()))
    }

    pub fn config(&self) -> Result<AppConfig> {
        Ok(self.lock_engine()?.config.clone())
    }

    pub fn reload_config(&self, mut config: AppConfig) -> Result<()> {
        let mut engine = self.lock_engine()?;
        // A preferences dialog may have been opened before the last native drag.
        config.desktop.pill_x = engine.config.desktop.pill_x;
        config.desktop.pill_y = engine.config.desktop.pill_y;
        engine.reload_config(config, true)?;
        let schedule = WatchSchedule::from_engine(&engine);
        self.schedule_tx.send_if_modified(|current| {
            if *current == schedule {
                return false;
            }
            *current = schedule;
            true
        });
        Ok(())
    }

    pub fn update_pill_position(&self, x: i32, y: i32) -> Result<()> {
        self.update_desktop_settings(|desktop, _| {
            desktop.pill_x = Some(x);
            desktop.pill_y = Some(y);
        })
    }

    /// Apply a native host's preferences and drag position in one disk write.
    /// Neither group affects the source watch schedule.
    pub fn update_desktop_settings(
        &self,
        edit: impl FnOnce(&mut DesktopConfig, &mut WebServerConfig),
    ) -> Result<()> {
        let mut engine = self.lock_engine()?;
        let mut config = engine.config.clone();
        edit(&mut config.desktop, &mut config.web_server);
        if config.desktop != engine.config.desktop || config.web_server != engine.config.web_server
        {
            engine.reload_config(config, true)?;
        }
        Ok(())
    }

    pub fn preview_pricing_update(&self) -> Result<crate::model::PricingDiffReport> {
        let (pricing, url, path) = {
            let engine = self.lock_engine()?;
            (
                engine.pricing.clone(),
                engine.config.pricing.custom_feed_url.clone(),
                engine.fetched_pricing_path.clone(),
            )
        };
        Ok(preview_official_pricing_update(
            &pricing,
            url.as_deref(),
            Some(&path),
        ))
    }

    pub fn apply_pricing_update(
        &self,
        proposed_toml: &str,
        file_version: &str,
    ) -> Result<DashboardViewModel> {
        let mut engine = self.lock_engine()?;
        let path = engine.fetched_pricing_path.clone();
        let scopes = engine.scopes();
        let revision = engine.revision.saturating_add(1);
        let now = Utc::now().timestamp_millis();
        let QuotaEngine {
            config,
            diagnostics,
            ledger,
            pricing_inputs,
            ..
        } = &mut *engine;
        let (_, (inputs, pricing, warning, projection)) =
            write_fetched_pricing(&path, proposed_toml, Some(file_version), |_| {
                let (inputs, warning) = pricing_inputs.read_available(&path);
                let inputs = inputs.replacing_fetched(proposed_toml);
                let pricing = inputs.catalog(&config.pricing.overrides)?;
                let projection = project_dashboard(
                    ledger,
                    &pricing,
                    config,
                    &scopes,
                    diagnostics,
                    revision,
                    now,
                    &[],
                )?;
                Ok((inputs, pricing, warning, projection))
            })?;
        engine.provider_refresh = projection.refresh;
        engine.data_generations.clear();
        let mut dashboard = projection.dashboard;
        let pill = projection.pill;
        engine.pricing = pricing;
        engine.pricing_inputs = inputs;
        dashboard.pricing_warning.clone_from(&warning);
        engine.pricing_warning = warning;
        engine.pricing_revision += 1;
        dashboard.pricing_revision = engine.pricing_revision;
        let alerts = engine.install_snapshot(dashboard.clone(), pill, &scopes);
        self.updates.publish(&engine);
        self.updates.deliver_alerts(&mut engine, alerts);
        // Persist the recalculated archive and collect any new source events after commit.
        self.trigger_rebuild();
        Ok(dashboard)
    }

    /// Resolve aliases and update only pricing while holding the same lock as desktop edits.
    pub fn edit_pricing_override(
        &self,
        model_id: &str,
        edit: Option<crate::pricing::PriceOverrideEdit>,
    ) -> Result<crate::config::PricingConfig> {
        let mut engine = self.lock_engine()?;
        let mut config = engine.config.clone();
        engine
            .pricing
            .edit_override(&mut config.pricing.overrides, model_id, edit)?;
        engine.reload_config(config, true)?;
        Ok(engine.config.pricing.clone())
    }

    pub fn versioned_pricing(&self) -> Result<(u64, Vec<crate::model::EffectivePricingRow>)> {
        let engine = self.lock_engine()?;
        Ok((engine.pricing_revision, engine.pricing.effective_rows()))
    }

    pub fn effective_pricing(&self) -> Result<Vec<crate::model::EffectivePricingRow>> {
        Ok(self.lock_engine()?.pricing.effective_rows())
    }

    pub fn trigger_rebuild(&self) {
        let _ = self.force_tx.try_send(RefreshMode::Rebuild);
    }

    pub fn trigger_force_refresh(&self) {
        let _ = self.force_tx.try_send(RefreshMode::Verify);
    }

    pub fn refresh_after_config_change(&self) -> Result<()> {
        let mut engine = self.lock_engine()?;
        self.updates.refresh(
            &mut engine,
            RefreshMode::Rebuild,
            Utc::now().timestamp_millis(),
        )?;
        Ok(())
    }

    pub fn refresh_published(&self) -> Result<()> {
        let mut engine = self.lock_engine()?;
        self.updates.refresh(
            &mut engine,
            RefreshMode::Verify,
            Utc::now().timestamp_millis(),
        )?;
        Ok(())
    }

    pub fn force_refresh(&self) -> Result<DashboardViewModel> {
        let mut engine = self.lock_engine()?;
        self.updates.refresh(
            &mut engine,
            RefreshMode::Verify,
            Utc::now().timestamp_millis(),
        )?;
        Ok(engine
            .latest_dashboard
            .as_deref()
            .expect("refreshed dashboard")
            .clone())
    }

    fn ensure_fresh(&self, engine: &mut QuotaEngine) -> Result<()> {
        let now_ms = Utc::now().timestamp_millis();
        if engine.snapshot_needs_refresh(now_ms) {
            self.updates
                .refresh(engine, RefreshMode::Automatic, now_ms)?;
        }
        Ok(())
    }

    /// Initialize deferred subscribers without copying either published view.
    pub fn ensure_published(&self) -> Result<()> {
        let mut engine = self.lock_engine()?;
        self.ensure_fresh(&mut engine)
    }

    pub fn current_dashboard(&self) -> Result<DashboardViewModel> {
        let mut engine = self.lock_engine()?;
        self.ensure_fresh(&mut engine)?;
        Ok(engine
            .latest_dashboard
            .as_deref()
            .expect("populated dashboard")
            .clone())
    }

    pub fn session_requests(&self, query: &SessionRequestsQuery) -> Result<SessionRequestsPage> {
        let engine = self.lock_engine()?;
        let key = match query.provider {
            ProviderId::Antigravity if engine.config.antigravity.enabled => {
                engine.agy_provider.scope_key()
            }
            ProviderId::Codex if engine.config.codex.enabled => engine.codex_provider.scope_key(),
            _ => return Ok(SessionRequestsPage::default()),
        };
        engine.ledger.session_requests(
            ScanScope {
                provider: query.provider,
                key: &key,
            },
            &query.session_id,
            query.before.as_ref(),
        )
    }

    pub fn current_pill(&self) -> Result<PillSnapshot> {
        let mut engine = self.lock_engine()?;
        self.ensure_fresh(&mut engine)?;
        Ok(engine
            .latest_pill
            .as_deref()
            .expect("populated pill")
            .clone())
    }
}

fn reconcile_watches(
    watcher: Option<&mut RecommendedWatcher>,
    current: &mut HashMap<PathBuf, RecursiveMode>,
    schedule: &WatchSchedule,
) {
    let Some(watcher) = watcher else { return };
    let desired = schedule.targets();
    current.retain(|path, mode| {
        if desired.get(path) == Some(mode) {
            return true;
        }
        let _ = watcher.unwatch(path);
        false
    });
    for (path, mode) in desired {
        if !current.contains_key(&path) && watcher.watch(&path, mode).is_ok() {
            current.insert(path, mode);
        }
    }
}

#[derive(Default)]
struct PendingPaths {
    paths: HashSet<PathBuf>,
    full: bool,
}

fn next_scan(
    updates: &Updates,
    last_run: Instant,
    idle: Instant,
    debounce: Option<Instant>,
) -> Instant {
    let now = Instant::now();
    let wall_ms = Utc::now().timestamp_millis();
    let mut due = idle.min(debounce.unwrap_or(idle));
    let mut deadline = updates.deferred_logs_ms.load(Ordering::Relaxed);
    if let Some(snapshot) = updates.published.borrow().as_ref() {
        for expiry in snapshot.next_rolling_expiry_ms.into_iter().chain(
            snapshot
                .pill
                .providers
                .iter()
                .filter_map(|badge| badge.reset_at_ms),
        ) {
            deadline = deadline.min(expiry);
        }
    }
    if deadline != i64::MAX {
        let delay = Duration::from_millis(deadline.saturating_sub(wall_ms).max(0) as u64);
        if let Some(at) = now.checked_add(delay) {
            due = due.min(at);
        }
    }
    due.max(last_run + Duration::from_millis(MIN_AUTO_REFRESH_GAP_MS))
}

async fn watch_sources(
    engine: Arc<Mutex<QuotaEngine>>,
    updates: Updates,
    mut force_rx: mpsc::Receiver<RefreshMode>,
    mut schedule_rx: watch::Receiver<WatchSchedule>,
) {
    let (fs_tx, mut fs_rx) = mpsc::channel(1);
    let event_schedule = schedule_rx.clone();
    let pending = Arc::new(Mutex::new(PendingPaths::default()));
    let pending_events = pending.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let mut changes = pending_events.lock().unwrap();
        let relevant = match event {
            Ok(event) => event_schedule.borrow().record(&event, &mut changes),
            Err(_) => {
                changes.full = true;
                true
            }
        };
        if relevant {
            let _ = fs_tx.try_send(());
        }
    })
    .ok();
    let mut watched = HashMap::new();
    let mut schedule = schedule_rx.borrow_and_update().clone();
    reconcile_watches(watcher.as_mut(), &mut watched, &schedule);
    let mut last_run = Instant::now();
    let mut idle_deadline = last_run + schedule.idle;
    let mut debounce_deadline = None;

    loop {
        let wake = next_scan(&updates, last_run, idle_deadline, debounce_deadline);
        let mode = tokio::select! {
            _ = updates.deadline_changed.notified() => continue,
            requested = force_rx.recv() => {
                let Some(requested) = requested else { break };
                requested
            }
            Ok(()) = schedule_rx.changed() => {
                schedule = schedule_rx.borrow_and_update().clone();
                reconcile_watches(watcher.as_mut(), &mut watched, &schedule);
                pending.lock().unwrap().full = true;
                idle_deadline = Instant::now() + schedule.idle;
                continue;
            }
            Some(()) = fs_rx.recv() => {
                debounce_deadline = Some(Instant::now() + Duration::from_millis(WATCH_DEBOUNCE_MS));
                continue;
            }
            _ = tokio::time::sleep_until(wake.into()) => RefreshMode::Automatic,
        };

        let changes = std::mem::take(&mut *pending.lock().unwrap());
        // An idle sweep is mandatory even under continuous activity. A rename,
        // dropped notification, or unknown path must never imply deletion.
        let full =
            changes.full || mode != RefreshMode::Automatic || Instant::now() >= idle_deadline;
        let paths = (!full).then(|| changes.paths.into_iter().collect::<Vec<_>>());
        debounce_deadline = None;
        reconcile_watches(watcher.as_mut(), &mut watched, &schedule);
        let scan_engine = Arc::clone(&engine);
        let scan_updates = updates.clone();
        let succeeded = match tokio::task::spawn_blocking(move || {
            let mut engine = scan_engine.lock().ok()?;
            Some(scan_updates.refresh_sources(
                &mut engine,
                mode,
                Utc::now().timestamp_millis(),
                paths.as_deref(),
            ))
        })
        .await
        {
            Ok(Some(Ok(_))) => true,
            Ok(Some(Err(err))) => {
                eprintln!("本地扫描失败: {err:#}");
                false
            }
            _ => break,
        };
        last_run = Instant::now();
        if !succeeded {
            pending.lock().unwrap().full = true;
            idle_deadline = last_run + schedule.idle.min(Duration::from_secs(5));
        } else if full {
            idle_deadline = last_run + schedule.idle;
        }
    }
}

pub fn default_config_location() -> PathBuf {
    default_config_path()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{apply_fetched_pricing_toml, build_pricing_diff_report_with_existing};

    #[test]
    fn rolling_expirations_reuse_only_unchanged_provider_data() {
        use crate::forecast::{FIVE_HOUR_MS, WEEKLY_MS};
        use chrono::{Local, TimeZone};
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mut config = AppConfig::default();
        config.codex.codex_home = Some(home.into());
        config.antigravity.cli_dir = Some(home.join("cli"));
        config.antigravity.app_dir = Some(home.join("app"));
        config.antigravity.live_file = Some(home.join("live.json"));
        let mut engine = QuotaEngine::new(
            config,
            home.join("config.toml"),
            home.join("pricing.toml"),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        let now = Local
            .with_ymd_and_hms(2026, 12, 15, 12, 0, 0)
            .unwrap()
            .timestamp_millis();
        let boundary = now - FIVE_HOUR_MS;
        let event = |at, tokens, total| {
            let record = json!({
                "timestamp": Utc.timestamp_millis_opt(at).unwrap().to_rfc3339(),
                "type": "event_msg",
                "payload": {"type": "token_count", "model": "gpt-5.6-sol", "info": {
                    "last_token_usage": {"input_tokens": tokens, "output_tokens": tokens / 10},
                    "total_token_usage": {"input_tokens": total, "output_tokens": total / 10}
                }}
            });
            format!("{record}\n")
        };
        let sessions = home.join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let path = sessions.join("rollout-2026-12-15-11111111-2222-3333-4444-555555555555.jsonl");
        let mut lines = event(now - WEEKLY_MS + 30_000, 500, 500)
            + &event(boundary, 100, 600)
            + &event(boundary, 200, 800)
            + &event(boundary + 120_000, 300, 1100);
        std::fs::write(&path, &lines).unwrap();
        engine.refresh_inner(RefreshMode::Rebuild, now).unwrap();
        // Exercise TPS baselines as well as the token and money aggregates.
        engine
            .ledger
            .execute_raw_for_test("UPDATE usage_events SET output_duration_ms = 1000")
            .unwrap();
        engine.refresh_inner(RefreshMode::Rebuild, now).unwrap();
        assert_eq!(engine.next_rolling_expiry_ms(), Some(now + 1));
        assert_eq!(
            engine.latest_dashboard.as_ref().unwrap().providers[1]
                .windows
                .five_hour
                .requests,
            3
        );

        let check = |engine: &mut QuotaEngine, at, expected| {
            assert!(engine.refresh_inner(RefreshMode::Automatic, at).unwrap().0);
            let reference = project_dashboard(
                &engine.ledger,
                &engine.pricing,
                &engine.config,
                &engine.scopes(),
                &engine.diagnostics,
                engine.revision,
                at,
                &[],
            )
            .unwrap();
            let actual = &engine.latest_dashboard.as_ref().unwrap().providers[1];
            assert_eq!(actual.windows.five_hour.uncached_input_tokens, expected);
            assert_eq!(json!(actual), json!(reference.dashboard.providers[1]));
        };
        check(&mut engine, now + 1, 300);
        assert_eq!(engine.next_rolling_expiry_ms(), Some(now + 30_001));
        check(&mut engine, now + 30_001, 300);
        assert_eq!(engine.next_rolling_expiry_ms(), Some(now + 120_001));
        assert_eq!(
            engine.provider_refresh[&ProviderId::Codex].projected_at_ms,
            now
        );

        lines.push_str(&event(now, 400, 1500));
        std::fs::write(&path, lines).unwrap();
        check(&mut engine, now + 70_000, 700);
        check(&mut engine, now + 120_001, 400);
        assert_eq!(
            engine.provider_refresh[&ProviderId::Codex].projected_at_ms,
            now + 70_000
        );
        assert_eq!(
            engine.provider_refresh[&ProviderId::Antigravity].projected_at_ms,
            now
        );

        let mut cfg = engine.config.clone();
        cfg.pricing.overrides.insert(
            "gpt-5.6-sol".into(),
            crate::config::ModelPriceOverride {
                input_per_m: 100.0,
                ..Default::default()
            },
        );
        engine.reload_config(cfg, false).unwrap();
        check(&mut engine, now + 130_000, 400);
        let codex = &engine.latest_dashboard.as_ref().unwrap().providers[1];
        assert!((codex.windows.five_hour.total_cost_usd - 0.04).abs() < 1e-9);
        check(&mut engine, now + FIVE_HOUR_MS + 1, 0);
    }

    #[test]
    fn unrelated_codex_and_live_directory_changes_do_not_schedule_a_sweep() {
        use notify::event::{CreateKind, ModifyKind};

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex");
        let live = dir.path().join("gemini/agy-quota-live.json");
        let mut config = AppConfig::default();
        config.codex.codex_home = Some(home.clone());
        config.antigravity.live_file = Some(live.clone());
        let engine = QuotaEngine::new(
            config,
            dir.path().join("config.toml"),
            dir.path().join("pricing.toml"),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        let schedule = WatchSchedule::from_engine(&engine);
        let mut changes = PendingPaths::default();
        for path in [
            home.join("state.sqlite-wal"),
            home.join("tmp/output"),
            live.with_file_name("other.json"),
        ] {
            let event = Event::new(notify::EventKind::Create(CreateKind::File)).add_path(path);
            assert!(!schedule.record(&event, &mut changes));
        }
        for path in [
            home.join("sessions/a.jsonl"),
            home.join("archived_sessions/b.jsonl"),
            home.join("logs_2.sqlite"),
            home.join("logs_2.sqlite-wal"),
            home.join("logs_2.sqlite-shm"),
            home.join("logs_2.sqlite-journal"),
            live,
        ] {
            let event = Event::new(notify::EventKind::Modify(ModifyKind::Any)).add_path(path);
            assert!(schedule.record(&event, &mut changes));
        }
        assert!(!changes.full);
        assert_eq!(changes.paths.len(), 7);
        let created = Event::new(notify::EventKind::Create(CreateKind::Folder))
            .add_path(home.join("sessions"));
        assert!(schedule.record(&created, &mut changes));
        assert!(changes.full);
    }

    #[tokio::test]
    async fn native_snapshots_share_data_and_reuse_unchanged_publications() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.codex.enabled = false;
        config.antigravity.enabled = false;
        let engine = QuotaEngine::new(
            config,
            dir.path().join("config.toml"),
            dir.path().join("pricing.toml"),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        let hub = WatchHub::start(engine).unwrap();
        let initial = hub.published().unwrap();
        {
            let mut engine = hub.lock_engine().unwrap();
            assert!(Arc::ptr_eq(
                engine.latest_dashboard.as_ref().unwrap(),
                &initial.dashboard
            ));
            assert!(Arc::ptr_eq(
                engine.latest_pill.as_ref().unwrap(),
                &initial.pill
            ));
            assert!(!hub
                .updates
                .refresh(
                    &mut engine,
                    RefreshMode::Automatic,
                    initial.dashboard.generated_at_ms
                )
                .unwrap());
        }
        assert!(Arc::ptr_eq(&initial, &hub.published().unwrap()));
        hub.refresh_after_config_change().unwrap();
        let after_save = hub.published().unwrap();
        assert!(after_save.dashboard.revision > initial.dashboard.revision);
        hub.refresh_published().unwrap();
        assert!(hub.published().unwrap().dashboard.revision > after_save.dashboard.revision);
    }

    #[tokio::test]
    async fn saving_pill_coordinates_preserves_external_config_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "usdToCny = 7.25\n[antigravity]\nenabled = false\n[codex]\nenabled = false\n",
        )
        .unwrap();
        let (config, _) = load_config(Some(&path)).unwrap();
        let engine = QuotaEngine::new(
            config,
            path.clone(),
            dir.path().join("pricing.fetched.toml"),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        let hub = WatchHub::start_deferred(engine).unwrap();
        let edited = "# manually edited\nusdToCny = 9.5\ncustomField = true\ndesktop = { showPill = false, pillX = 10, pillY = 20 }\n";
        std::fs::write(&path, edited).unwrap();
        hub.update_pill_position(-45, 600).unwrap();
        let (saved, _) = load_config(Some(&path)).unwrap();
        assert_eq!(saved.usd_to_cny, 9.5);
        assert!(!saved.desktop.show_pill);
        assert_eq!(
            (saved.desktop.pill_x, saved.desktop.pill_y),
            (Some(-45), Some(600))
        );
        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(contents.contains("# manually edited") && contents.contains("customField = true"));

        std::fs::write(&path, "incomplete = [").unwrap();
        assert!(hub.update_pill_position(10, 40).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "incomplete = [");
        assert_eq!(hub.config().unwrap().desktop.pill_x, Some(-45));
    }

    #[tokio::test]
    async fn pricing_apply_rejects_stale_previews_and_preserves_file_on_rebuild_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.codex.codex_home = Some(dir.path().join("codex"));
        config.antigravity.enabled = false;
        config.antigravity.cli_dir = Some(dir.path().join("agy-cli"));
        config.antigravity.app_dir = Some(dir.path().join("agy-app"));
        let path = dir.path().join("pricing.fetched.toml");
        let original = "schema_version = 1\ncatalog_date = \"2026-11-28\"\n";
        let next = "schema_version = 1\ncatalog_date = \"2026-11-30\"\n";
        let engine = QuotaEngine::new(
            config,
            dir.path().join("config.toml"),
            path.clone(),
            Ledger::open_in_memory().unwrap(),
        )
        .unwrap();
        let hub = WatchHub::start(engine).unwrap();
        let version = || {
            build_pricing_diff_report_with_existing(
                &PricingCatalog::builtin_only(),
                Some(&path),
                vec![],
                vec![],
                Utc::now().timestamp_millis(),
            )
            .file_version
            .unwrap()
        };

        let stale = version();
        apply_fetched_pricing_toml(&path, original).unwrap();
        assert!(hub.apply_pricing_update(next, &stale).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        let current = version();
        let vm = hub.apply_pricing_update(next, &current).unwrap();
        assert_eq!(vm.catalog_date, "2026-11-30");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), next);

        {
            let engine = hub.lock_engine().unwrap();
            engine
                .ledger
                .execute_raw_for_test("DROP TABLE usage_events")
                .unwrap();
        }
        let revision = hub.published().unwrap().dashboard.revision;
        assert!(hub.apply_pricing_update(original, &version()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), next);
        assert_eq!(hub.published().unwrap().dashboard.revision, revision);
    }
}
