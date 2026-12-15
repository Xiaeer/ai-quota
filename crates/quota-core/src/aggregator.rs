use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};

use crate::config::AppConfig;
use crate::forecast::{
    align_quota_cycle, compute_anti_nerf, compute_anti_throttle, compute_capacity_estimate,
    compute_quota_forecast, current_weekly_epoch_plan_tier, has_fixed_window_evidence,
    is_rolling_epoch, local_midnight_ms, resolve_weekly_window_context_with_hint,
    select_latest_account_snapshot, split_configuration_segments, split_quota_epochs, weighted_tps,
    window_mode_hint, WindowModeHint, FIVE_HOUR_MS, ROLLING_RESET_TOLERANCE_MS,
    SNAPSHOT_FRESHNESS_MS, WEEKLY_MS,
};
use crate::ledger::{normalize_plan_tier, usage_cutoff_ms, Ledger, DEFAULT_SCOPE_KEY};
use crate::model::{
    AntiThrottleView, CombinedDailyPoint, CombinedSummaryView, DailyPointView, DashboardViewModel,
    ForecastStatus, ForecastView, FreshnessState, ModelBreakdownView, PillHealthTone,
    PillProviderBadge, PillSnapshot, PricePeriodSummaryView, ProviderDiagnostics, ProviderId,
    ProviderView, QuotaBucketKind, QuotaCardView, QuotaSnapshot, QuotaSourceKind, ServiceTier,
    SessionSummaryView, SourceSummaryView, ThrottleStatus, TokenEquivalentCostsView,
    TpsSamplePoint, UsageAggregateView, UsageEvent, WeeklyCycleModelShare, WeeklyCycleRecord,
    WeeklyPointView, WindowBundleView, WindowKind,
};
use crate::pricing::{EventCostCalculation, PricingCatalog};

#[derive(Default)]
struct AggAcc {
    requests: u64,
    uncached_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
    total_cost_usd: f64,
    cache_savings_usd: f64,
    token_costs: TokenEquivalentCostsView,
    priced_tokens: u64,
    unpriced_tokens: u64,
    estimated_requests: u64,
    long_context_requests: u64,
    timed_requests: u64,
    timed_tokens: u64,
    timed_secs: f64,
    last_tps: Option<f64>,
    last_tps_at_ms: Option<i64>,
}

impl AggAcc {
    fn add(&mut self, ev: &UsageEvent, calc: &EventCostCalculation) {
        self.requests += 1;
        self.uncached_input = self.uncached_input.saturating_add(ev.uncached_input_tokens);
        self.cache_read = self.cache_read.saturating_add(ev.cache_read_tokens);
        self.cache_write = self.cache_write.saturating_add(ev.cache_write_tokens);
        self.output = self.output.saturating_add(ev.output_tokens);
        self.reasoning = self.reasoning.saturating_add(ev.reasoning_tokens);

        let costable = ev.total_input_tokens().saturating_add(ev.output_tokens);
        if calc.is_priced {
            self.priced_tokens = self.priced_tokens.saturating_add(costable);
        } else {
            self.unpriced_tokens = self.unpriced_tokens.saturating_add(costable);
        }
        if calc.is_estimated {
            self.estimated_requests += 1;
        }
        if calc.long_context_applied {
            self.long_context_requests += 1;
        }

        self.total_cost_usd += calc.total_usd;
        self.cache_savings_usd += calc.cache_savings_usd;
        self.token_costs.input_usd += calc.token_costs.input_usd;
        self.token_costs.uncached_input_usd += calc.token_costs.uncached_input_usd;
        self.token_costs.cached_input_usd += calc.token_costs.cached_input_usd;
        self.token_costs.cache_write_input_usd += calc.token_costs.cache_write_input_usd;
        self.token_costs.output_usd += calc.token_costs.output_usd;
        self.token_costs.reasoning_output_usd += calc.token_costs.reasoning_output_usd;
        self.token_costs.long_context_premium_usd += calc.token_costs.long_context_premium_usd;

        if let Some((toks, secs)) = ev.primary_tps_sample() {
            self.timed_requests += 1;
            self.timed_tokens = self.timed_tokens.saturating_add(toks);
            self.timed_secs += secs;
            let tps = toks as f64 / secs;
            if self
                .last_tps_at_ms
                .is_none_or(|prev| ev.timestamp_ms >= prev)
            {
                self.last_tps = Some(tps);
                self.last_tps_at_ms = Some(ev.timestamp_ms);
            }
        }
    }

    fn total_input(&self) -> u64 {
        self.uncached_input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    fn cache_hit_rate_pct(&self) -> f64 {
        crate::model::cache_hit_rate_pct(self.uncached_input, self.cache_read)
    }

    fn matches_cycle_usage(&self, cycle: &WeeklyCycleRecord) -> bool {
        let input = self.total_input();
        input == cycle.used_input_tokens
            && cycle
                .used_total_tokens
                .is_none_or(|n| n == input.saturating_add(self.output))
            && cycle.requests.is_none_or(|n| n == self.requests)
            && cycle
                .used_uncached_input_tokens
                .is_none_or(|n| n == self.uncached_input)
            && cycle
                .used_cache_read_tokens
                .is_none_or(|n| n == self.cache_read)
            && cycle
                .used_cache_write_tokens
                .is_none_or(|n| n == self.cache_write)
            && cycle.used_output_tokens.is_none_or(|n| n == self.output)
            && cycle
                .used_reasoning_tokens
                .is_none_or(|n| n == self.reasoning)
    }

    fn finish(&self, usd_to_cny: f64) -> UsageAggregateView {
        let total_input = self.total_input();
        let total_tokens = total_input.saturating_add(self.output);
        let cov_denom = self.priced_tokens.saturating_add(self.unpriced_tokens);
        let coverage_percent = if cov_denom == 0 {
            100.0
        } else {
            (self.priced_tokens as f64 / cov_denom as f64) * 100.0
        };
        let avg_tps = if self.timed_secs > 0.0 && self.timed_tokens > 0 {
            Some(self.timed_tokens as f64 / self.timed_secs)
        } else {
            None
        };

        UsageAggregateView {
            requests: self.requests,
            uncached_input_tokens: self.uncached_input,
            cache_read_tokens: self.cache_read,
            cache_write_tokens: self.cache_write,
            total_input_tokens: total_input,
            output_tokens: self.output,
            reasoning_tokens: self.reasoning,
            total_tokens,
            cache_hit_rate_pct: self.cache_hit_rate_pct(),
            total_cost_usd: self.total_cost_usd,
            total_cost_cny: self.total_cost_usd * usd_to_cny,
            cache_savings_usd: self.cache_savings_usd,
            cache_savings_cny: self.cache_savings_usd * usd_to_cny,
            token_costs: self.token_costs.clone(),
            priced_tokens: self.priced_tokens,
            unpriced_tokens: self.unpriced_tokens,
            coverage_percent,
            estimated_requests: self.estimated_requests,
            long_context_requests: self.long_context_requests,
            timed_requests: self.timed_requests,
            avg_tps,
            last_tps: self.last_tps,
            last_tps_at_ms: self.last_tps_at_ms,
        }
    }
}

pub fn build_dashboard(
    ledger: &mut Ledger,
    pricing: &PricingCatalog,
    cfg: &AppConfig,
    diagnostics_by_provider: &HashMap<ProviderId, ProviderDiagnostics>,
    revision: u64,
    now_ms: i64,
) -> Result<(DashboardViewModel, PillSnapshot)> {
    build_dashboard_scoped(
        ledger,
        pricing,
        cfg,
        &HashMap::new(),
        diagnostics_by_provider,
        revision,
        now_ms,
    )
}

pub fn build_dashboard_scoped(
    ledger: &mut Ledger,
    pricing: &PricingCatalog,
    cfg: &AppConfig,
    scopes: &HashMap<ProviderId, String>,
    diagnostics_by_provider: &HashMap<ProviderId, ProviderDiagnostics>,
    revision: u64,
    now_ms: i64,
) -> Result<(DashboardViewModel, PillSnapshot)> {
    let projection = project_dashboard(
        ledger,
        pricing,
        cfg,
        scopes,
        diagnostics_by_provider,
        revision,
        now_ms,
        &[],
    )?;
    projection.persist_archives(ledger)?;
    Ok((projection.dashboard, projection.pill))
}

pub(crate) struct DashboardProjection {
    pub dashboard: DashboardViewModel,
    pub pill: PillSnapshot,
    pub refresh: HashMap<ProviderId, ProviderRefresh>,
    archive_updates: Vec<(String, WeeklyCycleRecord)>,
}

impl DashboardProjection {
    pub fn persist_archives(&self, ledger: &mut Ledger) -> Result<()> {
        ledger.persist_cycles(
            self.archive_updates
                .iter()
                .map(|(scope, row)| (scope.as_str(), row)),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn project_dashboard(
    ledger: &Ledger,
    pricing: &PricingCatalog,
    cfg: &AppConfig,
    scopes: &HashMap<ProviderId, String>,
    diagnostics_by_provider: &HashMap<ProviderId, ProviderDiagnostics>,
    revision: u64,
    now_ms: i64,
    reusable: &[(&ProviderView, &ProviderRefresh)],
) -> Result<DashboardProjection> {
    let usd_to_cny = cfg.usd_to_cny;
    let mut provider_views = Vec::new();
    let mut archive_updates = Vec::new();
    let mut refresh = HashMap::new();

    for pid in [ProviderId::Antigravity, ProviderId::Codex] {
        let enabled = match pid {
            ProviderId::Antigravity => cfg.antigravity.enabled,
            ProviderId::Codex => cfg.codex.enabled,
        };
        let scope_key = scopes.get(&pid).map(String::as_str);
        let diag = diagnostics_by_provider
            .get(&pid)
            .filter(|_| enabled)
            .cloned()
            .unwrap_or_default();
        if let Some((previous, state)) = reusable
            .iter()
            .copied()
            .find(|(view, _)| view.provider == pid)
        {
            let mut view = previous.clone();
            let mut state = state.clone();
            state.advance_windows(&mut view, cfg, now_ms);
            view.diagnostics = diag;
            if pid == ProviderId::Antigravity {
                view.diagnostics.statusline_snapshot_at_ms =
                    previous.diagnostics.statusline_snapshot_at_ms;
            }
            view.snapshot_age_secs = view
                .five_hour_quota
                .iter()
                .chain(&view.weekly_quota)
                .filter(|card| !card.is_estimated)
                .filter_map(|card| card.observed_at_ms)
                .max()
                .map(|ts| ((now_ms - ts) / 1_000).max(0));
            for card in view
                .five_hour_quota
                .iter_mut()
                .chain(&mut view.weekly_quota)
                .chain(&mut view.secondary_buckets)
            {
                if let (Some(reset), Some(seconds)) = (card.reset_at_ms, &mut card.reset_in_secs) {
                    let remaining = (reset - now_ms) / 1_000;
                    *seconds = if card.is_estimated {
                        remaining.max(0)
                    } else {
                        remaining
                    };
                }
            }
            refresh.insert(pid, state);
            provider_views.push(view);
            continue;
        }
        let view =
            build_provider_view(pid, enabled, scope_key, ledger, pricing, cfg, diag, now_ms)?;
        for record in view.archive_updates {
            archive_updates.push((scope_key.unwrap_or(DEFAULT_SCOPE_KEY).to_owned(), record));
        }
        if enabled {
            refresh.insert(pid, view.refresh);
        }
        provider_views.push(view.view);
    }

    let combined = build_combined_summary(&provider_views, usd_to_cny);
    let vm = DashboardViewModel {
        revision,
        generated_at_ms: now_ms,
        local_date: local_date_at(now_ms)
            .unwrap_or_else(|| Local::now().date_naive())
            .to_string(),
        usage_history_from: retained_date(now_ms, cfg).to_string(),
        currency: cfg.currency,
        usd_to_cny,
        combined,
        providers: provider_views,
        catalog_date: pricing.catalog_date.clone(),
        pricing_revision: 0,
        pricing_warning: None,
    };
    let pill = build_pill_snapshot(&vm);
    Ok(DashboardProjection {
        dashboard: vm,
        pill,
        refresh,
        archive_updates,
    })
}

pub(crate) fn local_date_at(ms: i64) -> Option<NaiveDate> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|date| date.with_timezone(&Local).date_naive())
}

fn retained_date(now_ms: i64, cfg: &AppConfig) -> NaiveDate {
    local_date_at(usage_cutoff_ms(now_ms, cfg.usage_retention_days)).unwrap_or(NaiveDate::MIN)
}

struct ProviderProjection {
    view: ProviderView,
    archive_updates: Vec<WeeklyCycleRecord>,
    refresh: ProviderRefresh,
}

// Only the time-dependent part of a provider view needs these inputs. They
// are ordered by timestamp and priced once per generation of ledger data.
struct WindowInputs {
    events: Vec<UsageEvent>,
    costs: Vec<EventCostCalculation>,
    primary_bucket: Option<String>,
    today_start_ms: i64,
}

struct WindowAnalytics {
    models_this_week: Vec<ModelBreakdownView>,
    models_5h: Vec<ModelBreakdownView>,
    models_today: Vec<ModelBreakdownView>,
    models_rolling_7d: Vec<ModelBreakdownView>,
    anti_throttle: AntiThrottleView,
    tps_by_model_tier: Vec<AntiThrottleView>,
}

impl WindowInputs {
    fn since(&self, start_ms: i64) -> Range<usize> {
        self.events
            .partition_point(|event| event.timestamp_ms < start_ms)..self.events.len()
    }

    fn aggregate(&self, range: Range<usize>, usd_to_cny: f64) -> UsageAggregateView {
        let mut usage = AggAcc::default();
        for idx in range {
            usage.add(&self.events[idx], &self.costs[idx]);
        }
        usage.finish(usd_to_cny)
    }

    fn analytics(
        &self,
        provider: ProviderId,
        windows: &WindowBundleView,
        cfg: &AppConfig,
        now_ms: i64,
    ) -> WindowAnalytics {
        let rolling = self.since(now_ms - WEEKLY_MS);
        let history: Vec<_> = self.events[rolling.clone()].iter().collect();
        let week_indices: Vec<_> = self
            .since(windows.this_week_start_ms)
            .take_while(|&i| self.events[i].timestamp_ms < windows.this_week_end_ms)
            .filter(|&i| event_belongs_to_account(&self.events[i], self.primary_bucket.as_deref()))
            .collect();
        let week: Vec<_> = week_indices.iter().map(|&i| &self.events[i]).collect();
        let baselines = rolling_tps_baselines(
            provider,
            &history,
            cfg.alerts.throttle_consecutive_samples.max(1),
        );
        let models_this_week = build_model_breakdowns(
            provider,
            &self.events,
            &self.costs,
            week_indices,
            &baselines,
            windows.this_week.total_cost_usd,
            cfg.usd_to_cny,
            cfg,
        );
        let models = |indices: Range<usize>, total| {
            build_model_breakdowns(
                provider,
                &self.events,
                &self.costs,
                indices,
                &baselines,
                total,
                cfg.usd_to_cny,
                cfg,
            )
        };
        let models_rolling_7d = models(rolling, windows.rolling_7d.total_cost_usd);
        let (primary_model, primary_tier) =
            select_primary_model(provider, &models_this_week, &models_rolling_7d);
        let anti_throttle = compute_anti_throttle(
            provider,
            &primary_model,
            primary_tier,
            &week,
            &history,
            now_ms,
            cfg.alerts.throttle_drop_pct,
            cfg.alerts.throttle_consecutive_samples,
        );
        let tps_by_model_tier =
            build_tps_timelines(provider, &week, &history, &anti_throttle, now_ms, cfg);
        WindowAnalytics {
            models_this_week,
            models_5h: models(
                self.since(windows.five_hour_start_ms),
                windows.five_hour.total_cost_usd,
            ),
            models_today: models(
                self.since(self.today_start_ms),
                windows.today.total_cost_usd,
            ),
            models_rolling_7d,
            anti_throttle,
            tps_by_model_tier,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProviderRefresh {
    pub projected_at_ms: i64,
    pub rebuild_at_ms: Option<i64>,
    five_hour_expiry_ms: Option<i64>,
    seven_day_expiry_ms: Option<i64>,
    inputs: Option<Arc<WindowInputs>>,
}

impl ProviderRefresh {
    fn new(
        mut inputs: WindowInputs,
        windows: &WindowBundleView,
        now_ms: i64,
        rolling_week: bool,
        future_event: Option<i64>,
        future_snapshot: Option<i64>,
    ) -> Self {
        // A seven-day expiry can also change this week's totals on a rolling
        // quota plan. That case needs the archive and forecast calculations.
        const MAX_CACHED_REQUESTS: usize = 8_192;
        let five = inputs.since(windows.five_hour_start_ms);
        let seven = inputs.since(now_ms - WEEKLY_MS);
        let mut five_hour_expiry_ms = if windows.five_hour_is_quota_aligned {
            Some(windows.five_hour_start_ms.saturating_add(FIVE_HOUR_MS))
        } else {
            inputs.events[five.clone()]
                .first()
                .map(|e| expiry(e, FIVE_HOUR_MS))
        };
        let mut seven_day_expiry_ms = inputs.events[seven.clone()]
            .first()
            .map(|e| expiry(e, WEEKLY_MS));
        let fixed_end = (!rolling_week && windows.this_week_end_ms > now_ms)
            .then_some(windows.this_week_end_ms);
        let mut rebuild_at_ms = [future_event, future_snapshot, fixed_end]
            .into_iter()
            .flatten()
            .min();
        let earliest = windows
            .this_week_start_ms
            .min(inputs.today_start_ms)
            .min(windows.five_hour_start_ms);
        let all = inputs.since(earliest.min(now_ms - WEEKLY_MS));
        let mut keep_from = inputs.events.len();
        if !rolling_week && all.len() <= MAX_CACHED_REQUESTS && seven_day_expiry_ms.is_some() {
            keep_from = all.start;
        } else {
            rebuild_at_ms = rebuild_at_ms
                .into_iter()
                .chain(seven_day_expiry_ms.take())
                .min();
        }
        if !windows.five_hour_is_quota_aligned && five.len() <= MAX_CACHED_REQUESTS {
            keep_from = keep_from.min(five.start);
        } else {
            rebuild_at_ms = rebuild_at_ms
                .into_iter()
                .chain(five_hour_expiry_ms.take())
                .min();
        }
        let inputs = (keep_from < inputs.events.len()).then(|| {
            inputs.events.drain(..keep_from);
            inputs.costs.drain(..keep_from);
            inputs.events.shrink_to_fit();
            inputs.costs.shrink_to_fit();
            // Summaries already own all session details needed by the dashboard.
            for event in &mut inputs.events {
                event.session_title = None;
                event.session_id = String::new();
                event.source = String::new();
            }
            Arc::new(inputs)
        });
        Self {
            projected_at_ms: now_ms,
            rebuild_at_ms,
            five_hour_expiry_ms,
            seven_day_expiry_ms,
            inputs,
        }
    }

    pub fn next_expiry_ms(&self) -> Option<i64> {
        [
            self.rebuild_at_ms,
            self.five_hour_expiry_ms,
            self.seven_day_expiry_ms,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn advance_windows(&mut self, view: &mut ProviderView, cfg: &AppConfig, now_ms: i64) {
        if !view.windows.five_hour_is_quota_aligned {
            view.windows.five_hour_start_ms = now_ms - FIVE_HOUR_MS;
        }
        if view
            .weekly_quota
            .as_ref()
            .is_some_and(|card| card.window_mode == "rolling")
        {
            view.windows.this_week_start_ms =
                view.windows.this_week_start_ms.max(now_ms - WEEKLY_MS);
        }
        let Some(inputs) = &self.inputs else { return };
        let five_due = self.five_hour_expiry_ms.is_some_and(|at| at <= now_ms);
        let seven_due = self.seven_day_expiry_ms.is_some_and(|at| at <= now_ms);
        if !five_due && !seven_due {
            return;
        }
        let five = inputs.since(view.windows.five_hour_start_ms);
        if five_due {
            view.windows.five_hour = inputs.aggregate(five.clone(), cfg.usd_to_cny);
            if view
                .five_hour_quota
                .as_ref()
                .is_some_and(|card| card.is_estimated)
            {
                view.five_hour_quota = Some(offline_five_hour_card(
                    view.windows.five_hour.total_cost_usd,
                    cfg,
                    now_ms,
                ));
            }
            self.five_hour_expiry_ms = inputs.events[five.clone()]
                .first()
                .map(|ev| expiry(ev, FIVE_HOUR_MS));
        }
        if seven_due {
            let seven = inputs.since(now_ms - WEEKLY_MS);
            view.windows.rolling_7d = inputs.aggregate(seven.clone(), cfg.usd_to_cny);
            self.seven_day_expiry_ms = inputs.events[seven].first().map(|ev| expiry(ev, WEEKLY_MS));
            // Every model window and TPS timeline uses the seven-day baseline.
            let stats = inputs.analytics(view.provider, &view.windows, cfg, now_ms);
            view.models_this_week = stats.models_this_week;
            view.models_today = stats.models_today;
            view.models_5h = stats.models_5h;
            view.models_rolling_7d = stats.models_rolling_7d;
            view.anti_throttle = stats.anti_throttle;
            view.tps_by_model_tier = stats.tps_by_model_tier;
        } else {
            let baselines = view
                .models_rolling_7d
                .iter()
                .filter_map(|row| {
                    row.baseline_7d_tps
                        .map(|tps| ((row.model_id.clone(), row.service_tier), tps))
                })
                .collect();
            view.models_5h = build_model_breakdowns(
                view.provider,
                &inputs.events,
                &inputs.costs,
                five,
                &baselines,
                view.windows.five_hour.total_cost_usd,
                cfg.usd_to_cny,
                cfg,
            );
        }
        if self.five_hour_expiry_ms.is_none() && self.seven_day_expiry_ms.is_none() {
            self.inputs = None;
        }
    }
}

fn expiry(event: &UsageEvent, period_ms: i64) -> i64 {
    // The lower bound is inclusive, including requests with the same timestamp.
    event
        .timestamp_ms
        .saturating_add(period_ms)
        .saturating_add(1)
}

// Ledger snapshots are ordered by observation time. Select both account
// windows from the same uninterrupted plan period, even after Plus -> Pro
// -> Plus. Model buckets and missing plan labels cannot change the plan.
fn current_account_period(
    provider: ProviderId,
    snapshots: &[QuotaSnapshot],
    now_ms: i64,
) -> &[QuotaSnapshot] {
    if provider != ProviderId::Codex {
        return snapshots;
    }
    let mut current_plan: Option<&str> = None;
    let mut start_ms = now_ms;
    for snapshot in snapshots.iter().rev() {
        if snapshot.observed_at_ms > now_ms
            || snapshot.bucket_kind != QuotaBucketKind::Account
            || snapshot.window_kind == WindowKind::Other
        {
            continue;
        }
        let Some(plan) = snapshot
            .plan_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if current_plan.is_some_and(|current| !current.eq_ignore_ascii_case(plan)) {
            let start = snapshots.partition_point(|s| s.observed_at_ms < start_ms);
            return &snapshots[start..];
        }
        current_plan = Some(plan);
        start_ms = snapshot.observed_at_ms;
    }
    snapshots
}

#[allow(clippy::too_many_arguments)]
fn build_provider_view(
    provider: ProviderId,
    enabled: bool,
    scope_key: Option<&str>,
    ledger: &Ledger,
    pricing: &PricingCatalog,
    cfg: &AppConfig,
    mut diagnostics: ProviderDiagnostics,
    now_ms: i64,
) -> Result<ProviderProjection> {
    let usd_to_cny = cfg.usd_to_cny;
    let subscription_monthly_usd = match provider {
        ProviderId::Antigravity => cfg.antigravity.monthly_subscription_usd(),
        ProviderId::Codex => cfg.codex.monthly_subscription_usd(),
    };

    let snapshots = if enabled {
        ledger.load_quota_snapshots_scoped(Some(provider), scope_key, None)?
    } else {
        Vec::new()
    };
    if provider == ProviderId::Antigravity {
        diagnostics.statusline_snapshot_at_ms = snapshots
            .iter()
            .filter(|snapshot| snapshot.source_kind == QuotaSourceKind::Statusline)
            .map(|snapshot| snapshot.observed_at_ms)
            .max();
    }

    let account_period = current_account_period(provider, &snapshots, now_ms);
    let latest_5h = select_latest_account_snapshot(account_period, WindowKind::FiveHour, now_ms);
    let latest_wk = select_latest_account_snapshot(account_period, WindowKind::Weekly, now_ms);

    // Calendar week fallback boundaries (Monday 00:00 local)
    let now_local = DateTime::<Utc>::from_timestamp_millis(now_ms)
        .unwrap_or_else(Utc::now)
        .with_timezone(&Local);
    let today_date = now_local.date_naive();
    let today_start_ms = local_midnight_ms(today_date).unwrap_or(now_ms - 86_400_000);
    let days_from_mon = today_date.weekday().num_days_from_monday() as i64;
    let cal_week_start_date = today_date - Duration::days(days_from_mon);
    let cal_week_start_ms = local_midnight_ms(cal_week_start_date).unwrap_or(now_ms - WEEKLY_MS);
    let cal_week_end_ms = local_midnight_ms(cal_week_start_date + Duration::days(7))
        .unwrap_or(cal_week_start_ms + WEEKLY_MS);

    // Load persisted weekly cycles BEFORE resolving window mode so sparse rolling epochs that
    // dropped to 1 snapshot after 14-day retention pruning keep their persisted rolling mode.
    let archive_bucket_id = latest_wk
        .map(|s| s.bucket_id.as_str())
        .unwrap_or(match provider {
            ProviderId::Antigravity => "gemini-weekly",
            ProviderId::Codex => "codex",
        });
    let mut existing_cycles = if enabled {
        ledger.load_weekly_cycles_scoped(provider, scope_key, Some(archive_bucket_id), 32)?
    } else {
        Vec::new()
    };
    // Partition archive history strictly by canonical `plan_tier` so switching plans (e.g. Pro -> Plus)
    // can NEVER inherit the old plan's rolling hint, snap onto/overwrite the old plan's cycle key,
    // or compare against the old plan's Anti-Nerf baseline.
    let raw_wk_plan_norm = normalize_plan_tier(latest_wk.and_then(|s| s.plan_tier.as_deref()));
    let prior_rolling_hint = existing_cycles
        .iter()
        .rfind(|c| normalize_plan_tier(c.plan_tier.as_deref()) == raw_wk_plan_norm)
        .is_some_and(|c| {
            c.window_mode == "rolling"
                && latest_wk.is_some_and(|lw| {
                    lw.observed_at_ms >= c.cycle_start_ms
                        && lw.observed_at_ms < c.cycle_end_ms + WEEKLY_MS
                })
        });

    let weekly_series: Vec<&QuotaSnapshot> = snapshots
        .iter()
        .filter(|s| {
            s.window_kind == WindowKind::Weekly
                && latest_wk.is_some_and(|lw| {
                    s.bucket_id == lw.bucket_id && s.observed_at_ms <= lw.observed_at_ms
                })
        })
        .collect();
    let weekly_ctx = if provider == ProviderId::Codex {
        latest_wk.and_then(|lw| {
            resolve_weekly_window_context_with_hint(&weekly_series, lw, now_ms, prior_rolling_hint)
        })
    } else {
        None
    };
    let is_rolling_wk = weekly_ctx.is_some_and(|c| c.is_rolling);
    let window_mode_str = if is_rolling_wk { "rolling" } else { "fixed" };

    let (week_start_ms, week_end_ms, week_aligned, raw_archive_start_ms, raw_archive_end_ms) =
        if let Some(ctx) = weekly_ctx {
            let arch_end = if ctx.is_rolling {
                ctx.epoch_start_ms + WEEKLY_MS
            } else {
                ctx.window_end_ms
            };
            (
                ctx.window_start_ms,
                ctx.window_end_ms,
                true,
                ctx.epoch_start_ms,
                arch_end,
            )
        } else {
            match latest_wk.and_then(|s| s.reset_at_ms) {
                Some(reset_ms) if reset_ms > 86_400_000 => {
                    let (s, e) = align_quota_cycle(reset_ms, WEEKLY_MS, now_ms);
                    (s, e, true, s, e)
                }
                _ => (
                    cal_week_start_ms,
                    cal_week_end_ms,
                    false,
                    cal_week_start_ms,
                    cal_week_end_ms,
                ),
            }
        };

    // Match `Ledger::backfill_empty_archive_plan_tiers`: infer missing weekly `plan_tier` ONLY from
    // weekly snapshots inside the CURRENT quota epoch of THIS cycle (never across a weekly reset!).
    let latest_wk_plan_norm = if !raw_wk_plan_norm.is_empty() {
        raw_wk_plan_norm
    } else {
        current_weekly_epoch_plan_tier(
            &weekly_series,
            raw_archive_start_ms,
            raw_archive_end_ms,
            is_rolling_wk,
        )
        .unwrap_or_default()
    };
    let latest_wk_plan_opt = if latest_wk_plan_norm.is_empty() {
        None
    } else {
        Some(latest_wk_plan_norm.clone())
    };
    // A newer weekly-only Pro report supersedes a legacy 5h limit. Use
    // the observed plan for this cycle, never the configured billing price.
    // If the service sends both windows again, honor the new 5h reading.
    let weekly_quota_only = provider == ProviderId::Codex
        && matches!(
            latest_wk_plan_norm.replace([' ', '-', '_'], "").as_str(),
            "pro" | "prolite" | "pro100" | "pro200" | "pro500"
        )
        && latest_wk.is_some_and(|weekly| {
            latest_5h.is_none_or(|five| {
                five.disabled
                    || five.used_percent.is_none()
                    || five.observed_at_ms < weekly.observed_at_ms
            })
        });
    let latest_5h = latest_5h.filter(|_| !weekly_quota_only);
    let plan_tier = latest_wk
        .and_then(|s| s.plan_tier.clone())
        .filter(|plan| !plan.trim().is_empty())
        .or_else(|| latest_5h.and_then(|s| s.plan_tier.clone()))
        .or_else(|| {
            latest_wk_plan_opt
                .clone()
                .filter(|_| provider == ProviderId::Codex)
        })
        .or_else(|| {
            Some(match provider {
                ProviderId::Antigravity => cfg.antigravity.plan.clone(),
                ProviderId::Codex => cfg.codex.plan.clone(),
            })
        });

    // Usage remains available as a rolling statistic without a quota window.
    let (five_h_start_ms, five_h_aligned) = match latest_5h.and_then(|s| s.reset_at_ms) {
        Some(reset_ms) if reset_ms > 86_400_000 => {
            let (s, _) = align_quota_cycle(reset_ms, FIVE_HOUR_MS, now_ms);
            (s, true)
        }
        _ => (now_ms - FIVE_HOUR_MS, false),
    };

    let same_plan_cycles: Vec<&WeeklyCycleRecord> = existing_cycles
        .iter()
        .filter(|c| normalize_plan_tier(c.plan_tier.as_deref()) == latest_wk_plan_norm)
        .collect();

    let rolling_7d_start_ms = now_ms - WEEKLY_MS;
    let future_leeway_ms = now_ms + 5 * 60_000;
    let latest_wk_obs_ms = latest_wk.map(|s| s.observed_at_ms);
    // Align BOTH the start and end of the snapshot-aligned usage window to `latest_wk.observed_at_ms`
    // so an older rolling weekly snapshot includes `[obs - 7d, obs]` instead of losing `[obs - 7d, now - 7d)`.
    let snap_week_start_ms = match latest_wk {
        Some(lw) if provider == ProviderId::Codex => resolve_weekly_window_context_with_hint(
            &weekly_series,
            lw,
            lw.observed_at_ms,
            prior_rolling_hint,
        )
        .map(|c| c.window_start_ms)
        .unwrap_or(week_start_ms),
        Some(lw) => match lw.reset_at_ms {
            Some(reset_ms) if reset_ms > 86_400_000 => {
                align_quota_cycle(reset_ms, WEEKLY_MS, lw.observed_at_ms).0
            }
            _ => week_start_ms,
        },
        None => week_start_ms,
    };

    // Aggregate windows, daily, weekly, models, sessions, sources
    let mut agg_5h = AggAcc::default();
    let mut agg_today = AggAcc::default();
    let mut agg_week = AggAcc::default();
    let mut agg_week_at_snap = AggAcc::default();
    let mut agg_7d = AggAcc::default();
    let mut agg_all = AggAcc::default();

    let mut daily_map: BTreeMap<NaiveDate, AggAcc> = BTreeMap::new();
    let mut weekly_map: BTreeMap<(i32, u32), (NaiveDate, AggAcc, BTreeSet<NaiveDate>)> =
        BTreeMap::new();
    let mut source_map: HashMap<String, (AggAcc, BTreeSet<String>)> = HashMap::new();
    let mut session_map: HashMap<String, SessionAcc> = HashMap::new();

    let mut events_week_at_snap_idx: Vec<usize> = Vec::new();

    let primary_bucket_id = latest_wk
        .map(|s| s.bucket_id.as_str())
        .or_else(|| latest_5h.map(|s| s.bucket_id.as_str()));

    // Active windows and archive repair can require more than seven days.
    // Include every fixed reset (with its alignment tolerance) and any legacy
    // row that still needs hydration. Older data contributes only to summaries.
    let mut detail_from = rolling_7d_start_ms
        .min(week_start_ms)
        .min(snap_week_start_ms)
        .min(five_h_start_ms)
        .min(today_start_ms)
        .min(raw_archive_start_ms.saturating_sub(300_000));
    for snap in &snapshots {
        if snap.window_kind == WindowKind::Weekly && snap.bucket_id == archive_bucket_id {
            if let Some(reset) = snap.reset_at_ms.filter(|r| *r > 86_400_000) {
                detail_from = detail_from.min(reset.saturating_sub(WEEKLY_MS + 300_000));
            }
        }
    }
    for cycle in &existing_cycles {
        if (missing_cycle_tokens(cycle) || cycle.models.is_empty()) && cycle.used_input_tokens > 0 {
            detail_from = detail_from.min(cycle.cycle_start_ms);
        }
    }

    let mut day = today_date;
    let mut day_range = 0..0;
    let mut summarize = |ev: &UsageEvent, calc: &EventCostCalculation| {
        agg_all.add(ev, calc);
        if !day_range.contains(&ev.timestamp_ms) {
            day = local_date_at(ev.timestamp_ms).unwrap_or(today_date);
            // Derive the next local midnight rather than assuming 24-hour days.
            day_range = ev.timestamp_ms
                ..day
                    .succ_opt()
                    .and_then(local_midnight_ms)
                    .unwrap_or(ev.timestamp_ms);
        }
        let local_date = day;
        daily_map.entry(local_date).or_default().add(ev, calc);

        let iso = local_date.iso_week();
        let wk_start =
            local_date - Duration::days(local_date.weekday().num_days_from_monday() as i64);
        let wk_entry = weekly_map
            .entry((iso.year(), iso.week()))
            .or_insert_with(|| (wk_start, AggAcc::default(), BTreeSet::new()));
        wk_entry.1.add(ev, calc);
        wk_entry.2.insert(local_date);

        let (source, ids) = if let Some(entry) = source_map.get_mut(&ev.source) {
            entry
        } else {
            source_map.entry(ev.source.clone()).or_default()
        };
        source.add(ev, calc);
        if !ids.contains(&ev.session_id) {
            ids.insert(ev.session_id.clone());
        }

        let sess = if let Some(session) = session_map.get_mut(&ev.session_id) {
            session
        } else {
            session_map
                .entry(ev.session_id.clone())
                .or_insert_with(|| SessionAcc {
                    source: ev.source.clone(),
                    title: ev.session_title.clone(),
                    first_at_ms: ev.timestamp_ms,
                    last_at_ms: ev.timestamp_ms,
                    model_counts: HashMap::new(),
                    agg: AggAcc::default(),
                })
        };
        if sess.title.is_none() && ev.session_title.is_some() {
            sess.title = ev.session_title.clone();
        }
        sess.first_at_ms = sess.first_at_ms.min(ev.timestamp_ms);
        sess.last_at_ms = sess.last_at_ms.max(ev.timestamp_ms);
        if let Some(count) = sess.model_counts.get_mut(&ev.model) {
            *count += 1;
        } else {
            sess.model_counts.insert(ev.model.clone(), 1);
        }
        sess.agg.add(ev, calc);
    };
    let events = if enabled {
        ledger.projection_events(provider, scope_key, detail_from, |batch| {
            for (ev, calc) in batch.iter().zip(pricing.calculate_sorted(batch)) {
                summarize(ev, &calc);
            }
        })?
    } else {
        Vec::new()
    };
    let calcs = pricing.calculate_sorted(&events);
    for (idx, (ev, calc)) in events.iter().zip(calcs.iter()).enumerate() {
        summarize(ev, calc);
        let belongs_primary = event_belongs_to_account(ev, primary_bucket_id);

        if ev.timestamp_ms >= five_h_start_ms && ev.timestamp_ms <= future_leeway_ms {
            agg_5h.add(ev, calc);
        }
        if ev.timestamp_ms >= today_start_ms && ev.timestamp_ms <= future_leeway_ms {
            agg_today.add(ev, calc);
        }
        if belongs_primary
            && ev.timestamp_ms >= week_start_ms
            && ev.timestamp_ms < week_end_ms
            && ev.timestamp_ms <= future_leeway_ms
        {
            agg_week.add(ev, calc);
        }
        if belongs_primary
            && latest_wk_obs_ms.is_some_and(|obs_ms| {
                ev.timestamp_ms >= snap_week_start_ms && ev.timestamp_ms <= obs_ms
            })
        {
            agg_week_at_snap.add(ev, calc);
            events_week_at_snap_idx.push(idx);
        }
        if ev.timestamp_ms >= rolling_7d_start_ms && ev.timestamp_ms <= future_leeway_ms {
            agg_7d.add(ev, calc);
        }
    }

    let win_5h = agg_5h.finish(usd_to_cny);
    let win_today = agg_today.finish(usd_to_cny);
    let win_week = agg_week.finish(usd_to_cny);
    let win_7d = agg_7d.finish(usd_to_cny);
    let win_all = agg_all.finish(usd_to_cny);

    // Build 5h & Weekly QuotaCardView (with offline budget fallback ONLY for Antigravity)
    let five_hour_quota = match latest_5h {
        Some(snap) => Some(build_quota_card(snap, &snapshots, "fixed", now_ms)),
        None if provider == ProviderId::Antigravity && win_all.requests > 0 => {
            Some(offline_five_hour_card(win_5h.total_cost_usd, cfg, now_ms))
        }
        None => None,
    };

    let weekly_quota = match latest_wk {
        Some(snap) => Some(build_quota_card(snap, &snapshots, window_mode_str, now_ms)),
        None if provider == ProviderId::Antigravity && win_all.requests > 0 => {
            Some(build_offline_estimated_card(
                "offline-weekly",
                "周额度 (离线预算估算)",
                WindowKind::Weekly,
                win_week.total_cost_usd,
                cfg.antigravity.fallback_weekly_budget_usd(),
                Some(week_end_ms),
                now_ms,
            ))
        }
        None => None,
    };

    // Secondary buckets (e.g., Antigravity 3P/Claude buckets or Codex spark bucket)
    let mut latest_secondary: BTreeMap<(String, String), &QuotaSnapshot> = BTreeMap::new();
    let account_start_ms = account_period.first().map(|s| s.observed_at_ms);
    for s in &snapshots {
        if s.observed_at_ms > now_ms {
            continue;
        }
        // An obsolete primary must not reappear under additional limits.
        if s.bucket_kind == QuotaBucketKind::Account
            && (account_start_ms.is_some_and(|start| s.observed_at_ms < start)
                || (weekly_quota_only && s.window_kind == WindowKind::FiveHour))
        {
            continue;
        }
        let is_primary_selected = latest_5h
            .is_some_and(|p| p.bucket_id == s.bucket_id && p.window_kind == s.window_kind)
            || latest_wk
                .is_some_and(|p| p.bucket_id == s.bucket_id && p.window_kind == s.window_kind);
        if is_primary_selected || s.bucket_kind == QuotaBucketKind::Other {
            continue;
        }
        let key = (s.bucket_id.clone(), s.window_kind.as_str().to_string());
        latest_secondary
            .entry(key)
            .and_modify(|prev| {
                if s.observed_at_ms > prev.observed_at_ms {
                    *prev = s;
                }
            })
            .or_insert(s);
    }
    let secondary_buckets: Vec<QuotaCardView> = latest_secondary
        .into_values()
        .map(|s| build_quota_card(s, &snapshots, "fixed", now_ms))
        .collect();

    // Overall provider freshness
    let latest_obs_ms = latest_5h
        .map(|s| s.observed_at_ms)
        .into_iter()
        .chain(latest_wk.map(|s| s.observed_at_ms))
        .max();
    let snapshot_age_secs = latest_obs_ms.map(|ts| ((now_ms - ts) / 1_000).max(0));
    let freshness = if let Some(card) = five_hour_quota.as_ref().or(weekly_quota.as_ref()) {
        card.freshness
    } else if win_all.requests > 0 {
        FreshnessState::OfflineEstimated
    } else {
        FreshnessState::Empty
    };

    // Archive active weekly cycle into permanent SQLite table for Anti-Nerf comparisons
    let weekly_used_pct = weekly_quota
        .as_ref()
        .filter(|q| !q.is_estimated)
        .and_then(|q| q.used_percent);
    let weekly_expired = weekly_quota
        .as_ref()
        .is_some_and(|q| q.freshness == FreshnessState::Expired);

    // Anchor rolling weekly archive buckets permanently onto the persisted `weekly_cycle_archive`
    // grid for the SAME `plan_tier` using `latest_wk.observed_at_ms` so pruning >14-day-old
    // `quota_snapshots` or switching plans can NEVER shift or overwrite another plan's cycle row!
    let anchor_ts = latest_wk_obs_ms.unwrap_or(now_ms);
    let (archive_cycle_start_ms, archive_cycle_end_ms) = if is_rolling_wk {
        if let Some(last) = same_plan_cycles.last() {
            if anchor_ts >= last.cycle_start_ms && anchor_ts < last.cycle_end_ms {
                (last.cycle_start_ms, last.cycle_end_ms)
            } else if anchor_ts >= last.cycle_end_ms {
                let steps = ((anchor_ts - last.cycle_start_ms) / WEEKLY_MS).max(1);
                let start = last.cycle_start_ms + steps * WEEKLY_MS;
                (start, start + WEEKLY_MS)
            } else if let Some(containing) = same_plan_cycles
                .iter()
                .find(|c| anchor_ts >= c.cycle_start_ms && anchor_ts < c.cycle_end_ms)
            {
                (containing.cycle_start_ms, containing.cycle_end_ms)
            } else {
                (raw_archive_start_ms, raw_archive_end_ms)
            }
        } else {
            (raw_archive_start_ms, raw_archive_end_ms)
        }
    } else {
        let s = same_plan_cycles
            .iter()
            .find(|c| (c.cycle_start_ms - raw_archive_start_ms).abs() <= 5 * 60_000)
            .map(|c| c.cycle_start_ms)
            .unwrap_or(raw_archive_start_ms);
        (s, s + WEEKLY_MS)
    };

    let active_fixed_peak_snap = if !is_rolling_wk && !weekly_expired && weekly_used_pct.is_some() {
        let latest_reset_ms = latest_wk
            .and_then(|lw| lw.reset_at_ms)
            .filter(|r| *r > 86_400_000);
        latest_reset_ms.and_then(|target_reset| {
            let account_series: Vec<&QuotaSnapshot> = weekly_series
                .iter()
                .copied()
                .filter(|s| s.bucket_kind == QuotaBucketKind::Account)
                .collect();
            let segments = split_configuration_segments(&account_series);
            segments.last().and_then(|seg| {
                let mode = window_mode_hint(seg);
                let epochs = split_quota_epochs(seg, mode);
                epochs.last().and_then(|epoch| {
                    epoch
                        .iter()
                        .copied()
                        .filter(|s| {
                            s.reset_at_ms
                                .is_some_and(|r| (r - target_reset).abs() <= 5 * 60_000)
                                && s.observed_at_ms >= snap_week_start_ms
                                && s.used_percent
                                    .is_some_and(|u| u.is_finite() && u > 0.0 && u <= 100.0)
                        })
                        .max_by(|a, b| {
                            a.used_percent
                                .unwrap_or(0.0)
                                .total_cmp(&b.used_percent.unwrap_or(0.0))
                                .then_with(|| a.observed_at_ms.cmp(&b.observed_at_ms))
                                .then_with(|| {
                                    (a.source_kind == QuotaSourceKind::StructuredLog)
                                        .cmp(&(b.source_kind == QuotaSourceKind::StructuredLog))
                                })
                        })
                })
            })
        })
    } else {
        None
    };

    let existing_active_cycle = same_plan_cycles
        .iter()
        .copied()
        .find(|cycle| cycle.cycle_start_ms == archive_cycle_start_ms);

    // Fixed-cycle calibration stays anchored to its peak when a later reading drops.
    let mut cal_agg_override: Option<(AggAcc, Vec<usize>, f64, i64)> = None;
    if let (Some(peak_snap), Some(latest_pct)) = (active_fixed_peak_snap, weekly_used_pct) {
        let peak_pct = peak_snap.used_percent.unwrap_or(0.0);
        if peak_pct > latest_pct {
            let (peak_agg, peak_indices) = aggregate_account_usage(
                &events,
                &calcs,
                primary_bucket_id,
                snap_week_start_ms..peak_snap.observed_at_ms.saturating_add(1),
            );
            if peak_agg.total_input() > 0 {
                cal_agg_override =
                    Some((peak_agg, peak_indices, peak_pct, peak_snap.observed_at_ms));
            }
        }
    }

    let available_pct = cal_agg_override
        .as_ref()
        .map(|(_, _, pct, _)| *pct)
        .or(weekly_used_pct);
    let archived_peak = existing_active_cycle.filter(|cycle| {
        !is_rolling_wk
            && !weekly_expired
            && cycle.window_mode == "fixed"
            && cycle.used_input_tokens > 0
            && available_pct.is_some_and(|pct| pct < cycle.max_used_percent)
    });
    let mut unpriced_peak = None;
    if let Some(peak) = archived_peak {
        let end = peak.cycle_end_ms.min(peak.updated_at_ms.saturating_add(1));
        let (peak_agg, peak_indices) =
            aggregate_account_usage(&events, &calcs, primary_bucket_id, peak.cycle_start_ms..end);
        if peak_agg.matches_cycle_usage(peak) {
            cal_agg_override = Some((
                peak_agg,
                peak_indices,
                peak.max_used_percent,
                peak.updated_at_ms,
            ));
        } else {
            // The saved counts still calibrate capacity. Money needs the original events
            // to compare against the baseline at the current prices.
            unpriced_peak = Some((peak.max_used_percent, peak.used_input_tokens));
        }
    }

    let (cal_agg, cal_ev_indices, cal_used_pct, cal_obs_ms): (
        &AggAcc,
        &[usize],
        Option<f64>,
        Option<i64>,
    ) = if let Some((ref peak_agg, ref peak_indices, peak_pct, peak_obs)) = cal_agg_override {
        (
            peak_agg,
            peak_indices.as_slice(),
            Some(peak_pct),
            Some(peak_obs),
        )
    } else {
        (
            &agg_week_at_snap,
            events_week_at_snap_idx.as_slice(),
            weekly_used_pct,
            latest_wk_obs_ms,
        )
    };

    let snap_input_tokens = cal_agg.total_input();
    let snap_total_tokens = snap_input_tokens.saturating_add(cal_agg.output);
    let snap_cost_usd = cal_agg.total_cost_usd;
    let snap_cache_hit_pct = cal_agg.cache_hit_rate_pct();
    let (radar_used_pct, radar_snap_input, radar_snap_cost) = unpriced_peak.map_or(
        (cal_used_pct, snap_input_tokens, snap_cost_usd),
        |(pct, input)| (Some(pct), input, 0.0),
    );

    let usage_retention_cutoff_ms = usage_cutoff_ms(now_ms, cfg.usage_retention_days);
    let mut provider_archive_updates = if enabled {
        collect_completed_fixed_cycle_archives(
            provider,
            archive_bucket_id,
            &snapshots,
            &events,
            &calcs,
            &existing_cycles,
            archive_cycle_start_ms,
            weekly_expired,
            usage_retention_cutoff_ms,
            now_ms,
        )
    } else {
        Vec::new()
    };

    let active_archive_update = (enabled && !weekly_expired && snap_input_tokens > 0)
        .then_some(cal_used_pct)
        .flatten()
        .filter(|used_pct| *used_pct > 0.0)
        // Keep the peak and its usage together even after a rolling window sheds usage.
        .filter(|used_pct| {
            existing_active_cycle.is_none_or(|prev| *used_pct >= prev.max_used_percent)
        })
        .map(|used_pct| {
            let inferred_usd = if snap_cost_usd > 0.0 {
                Some(snap_cost_usd * (100.0 / used_pct))
            } else {
                None
            };
            let inferred_input = if used_pct >= 1.0 {
                Some(((snap_input_tokens as f64) * (100.0 / used_pct)).round() as u64)
            } else {
                None
            };
            let inferred_total = if used_pct >= 1.0 {
                Some(((snap_total_tokens as f64) * (100.0 / used_pct)).round() as u64)
            } else {
                None
            };
            let models = summarize_cycle_models(provider, &events, &calcs, cal_ev_indices);
            WeeklyCycleRecord {
                provider,
                bucket_id: archive_bucket_id.to_string(),
                cycle_start_ms: archive_cycle_start_ms,
                cycle_end_ms: archive_cycle_end_ms,
                max_used_percent: used_pct,
                used_input_tokens: snap_input_tokens,
                used_total_tokens: Some(snap_total_tokens),
                requests: Some(cal_agg.requests),
                used_uncached_input_tokens: Some(cal_agg.uncached_input),
                used_cache_read_tokens: Some(cal_agg.cache_read),
                used_cache_write_tokens: Some(cal_agg.cache_write),
                used_output_tokens: Some(cal_agg.output),
                used_reasoning_tokens: Some(cal_agg.reasoning),
                cache_hit_rate_pct: snap_cache_hit_pct,
                used_cost_usd: snap_cost_usd,
                inferred_full_week_usd: inferred_usd,
                inferred_full_week_input_tokens: inferred_input,
                inferred_full_week_total_tokens: inferred_total,
                models,
                updated_at_ms: cal_obs_ms.unwrap_or(now_ms),
                window_mode: window_mode_str.to_string(),
                plan_tier: latest_wk_plan_opt.clone(),
            }
        });

    if let Some(update) = active_archive_update.filter(|row| Some(row) != existing_active_cycle) {
        provider_archive_updates.push(update);
    }

    for update in &provider_archive_updates {
        overlay_archive(&mut existing_cycles, update);
    }
    let hydrated_updates = hydrate_legacy_cycle_details(
        provider,
        &mut existing_cycles,
        Some(archive_bucket_id),
        &events,
        &calcs,
    );
    provider_archive_updates.extend(hydrated_updates);

    let capacity = compute_capacity_estimate(
        win_week.uncached_input_tokens,
        win_week.cache_read_tokens,
        win_week.cache_write_tokens,
        radar_snap_input,
        radar_used_pct,
        weekly_expired,
    );

    let anti_nerf = compute_anti_nerf(
        win_week.total_cost_usd,
        radar_snap_cost,
        radar_used_pct,
        weekly_expired,
        win_week.cache_hit_rate_pct,
        win_week.coverage_percent,
        usd_to_cny,
        archive_cycle_start_ms,
        archive_cycle_end_ms,
        latest_wk_plan_opt.as_deref(),
        &existing_cycles,
    );

    // Build daily, weekly, sessions, sources arrays
    let daily: Vec<DailyPointView> = daily_map
        .into_iter()
        .map(|(date, acc)| {
            let v = acc.finish(usd_to_cny);
            DailyPointView {
                date: date.format("%Y-%m-%d").to_string(),
                cost_usd: v.total_cost_usd,
                cost_cny: v.total_cost_cny,
                total_tokens: v.total_tokens,
                input_tokens: v.total_input_tokens,
                output_tokens: v.output_tokens,
                requests: v.requests,
                cache_hit_rate_pct: v.cache_hit_rate_pct,
            }
        })
        .collect();

    let retained_from = retained_date(now_ms, cfg);
    if enabled {
        let first_day = retained_from.max(today_date - Duration::days(364));
        let mut week_start =
            first_day - Duration::days(i64::from(first_day.weekday().num_days_from_monday()));
        while week_start <= today_date {
            let iso = week_start.iso_week();
            weekly_map
                .entry((iso.year(), iso.week()))
                .or_insert_with(|| (week_start, AggAcc::default(), BTreeSet::new()));
            week_start += Duration::days(7);
        }
    }
    let mut weekly: Vec<WeeklyPointView> = Vec::with_capacity(weekly_map.len());
    let mut prev_week: Option<(NaiveDate, f64)> = None;
    for ((iso_year, iso_week), (wk_start, acc, dates)) in weekly_map {
        let v = acc.finish(usd_to_cny);
        let wow = prev_week.and_then(|(prev_start, prev)| {
            if prev_start + Duration::days(7) == wk_start
                && prev_start >= retained_from
                && prev > 1e-6
            {
                Some(((v.total_cost_usd - prev) / prev) * 100.0)
            } else {
                None
            }
        });
        prev_week = Some((wk_start, v.total_cost_usd));
        weekly.push(WeeklyPointView {
            iso_year,
            iso_week,
            week_start: wk_start.format("%Y-%m-%d").to_string(),
            week_end: (wk_start + Duration::days(6))
                .format("%Y-%m-%d")
                .to_string(),
            active_days: dates.len(),
            wow_cost_delta_pct: wow,
            cost_usd: v.total_cost_usd,
            cost_cny: v.total_cost_cny,
            total_tokens: v.total_tokens,
            requests: v.requests,
            cache_hit_rate_pct: v.cache_hit_rate_pct,
        });
    }

    let sessions: Vec<SessionSummaryView> = session_map
        .into_iter()
        .map(|(session_id, acc)| {
            let primary_m = acc
                .model_counts
                .into_iter()
                .max_by(|(a, count_a), (b, count_b)| count_a.cmp(count_b).then_with(|| b.cmp(a)))
                .map(|(m, _)| m)
                .unwrap_or_else(|| "unknown".to_string());
            let v = acc.agg.finish(usd_to_cny);
            SessionSummaryView {
                session_id,
                provider,
                source: acc.source,
                title: acc.title,
                primary_model: primary_m,
                first_at_ms: acc.first_at_ms,
                last_at_ms: acc.last_at_ms,
                requests: v.requests,
                total_tokens: v.total_tokens,
                cache_hit_rate_pct: v.cache_hit_rate_pct,
                cost_usd: v.total_cost_usd,
                cost_cny: v.total_cost_cny,
            }
        })
        .collect();
    let sessions_by_tokens = ranked_sessions(&sessions, |a, b| b.total_tokens.cmp(&a.total_tokens));
    let sessions_by_time = ranked_sessions(&sessions, |a, b| b.last_at_ms.cmp(&a.last_at_ms));
    let sessions = ranked_sessions(&sessions, |a, b| b.cost_usd.total_cmp(&a.cost_usd));

    let mut sources: Vec<SourceSummaryView> = source_map
        .into_iter()
        .map(|(source, (acc, sess_ids))| {
            let v = acc.finish(usd_to_cny);
            SourceSummaryView {
                source,
                sessions: sess_ids.len(),
                requests: v.requests,
                total_tokens: v.total_tokens,
                cost_usd: v.total_cost_usd,
                cost_cny: v.total_cost_cny,
            }
        })
        .collect();
    sources.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd));

    let windows = WindowBundleView {
        five_hour: win_5h,
        five_hour_start_ms: five_h_start_ms,
        five_hour_is_quota_aligned: five_h_aligned,
        today: win_today,
        this_week: win_week,
        this_week_start_ms: week_start_ms,
        this_week_end_ms: week_end_ms,
        this_week_is_quota_aligned: week_aligned,
        rolling_7d: win_7d,
        all_time: win_all,
    };
    let eligible_end = events.partition_point(|e| e.timestamp_ms <= future_leeway_ms);
    let future_event = events
        .get(eligible_end)
        .map(|e| e.timestamp_ms - 5 * 60_000);
    let future_snapshot = snapshots
        .iter()
        .map(|s| s.observed_at_ms)
        .filter(|&ts| ts > now_ms)
        .min();
    let mut inputs = WindowInputs {
        events,
        costs: calcs,
        primary_bucket: primary_bucket_id.map(str::to_owned),
        today_start_ms,
    };
    inputs.events.truncate(eligible_end);
    inputs.costs.truncate(eligible_end);
    let stats = inputs.analytics(provider, &windows, cfg, now_ms);
    let refresh = ProviderRefresh::new(
        inputs,
        &windows,
        now_ms,
        is_rolling_wk,
        future_event,
        future_snapshot,
    );
    Ok(ProviderProjection {
        archive_updates: provider_archive_updates,
        refresh,
        view: ProviderView {
            provider,
            display_name: provider.display_name().to_string(),
            enabled,
            plan_tier,
            subscription_monthly_usd,
            freshness,
            snapshot_age_secs,
            weekly_quota_only,
            five_hour_quota,
            weekly_quota,
            secondary_buckets,
            capacity,
            anti_nerf,
            anti_throttle: stats.anti_throttle,
            tps_by_model_tier: stats.tps_by_model_tier,
            windows,
            models_this_week: stats.models_this_week,
            models_5h: stats.models_5h,
            models_today: stats.models_today,
            models_rolling_7d: stats.models_rolling_7d,
            daily,
            weekly,
            sessions,
            sessions_by_tokens,
            sessions_by_time,
            sources,
            diagnostics,
        },
    })
}

/// Match the ledger's weekly upsert when projecting the currently active archive.
fn overlay_archive(cycles: &mut Vec<WeeklyCycleRecord>, update: &WeeklyCycleRecord) {
    if let Some(previous) = cycles.iter_mut().find(|cycle| {
        cycle.cycle_start_ms == update.cycle_start_ms
            && normalize_plan_tier(cycle.plan_tier.as_deref())
                == normalize_plan_tier(update.plan_tier.as_deref())
    }) {
        if update.max_used_percent >= previous.max_used_percent {
            *previous = update.clone();
        }
    } else {
        cycles.push(update.clone());
        cycles.sort_by_key(|cycle| cycle.cycle_start_ms);
        cycles.drain(..cycles.len().saturating_sub(32));
    }
}

fn aggregate_account_usage(
    events: &[UsageEvent],
    calcs: &[EventCostCalculation],
    bucket_id: Option<&str>,
    window: Range<i64>,
) -> (AggAcc, Vec<usize>) {
    // The ledger returns events in timestamp order, with calculations in the same order.
    let first = events.partition_point(|ev| ev.timestamp_ms < window.start);
    let mut agg = AggAcc::default();
    let mut indices = Vec::new();
    for (index, (ev, calc)) in events.iter().zip(calcs).enumerate().skip(first) {
        if ev.timestamp_ms >= window.end {
            break;
        }
        if event_belongs_to_account(ev, bucket_id) {
            agg.add(ev, calc);
            indices.push(index);
        }
    }
    (agg, indices)
}

/// Archives completed fixed-window weekly cycles from snapshots older than the prune cutoff
/// before `prune_scopes` removes those raw snapshots, preserving up to `usage_retention_days`
/// of historical weekly cycles on first scan of older logs.
pub(crate) fn archive_completed_cycles_before_prune(
    ledger: &mut Ledger,
    pricing: &PricingCatalog,
    cfg: &AppConfig,
    provider: ProviderId,
    scope_key: &str,
    now_ms: i64,
) -> Result<()> {
    let snap_cutoff =
        now_ms.saturating_sub(i64::from(cfg.snapshot_retention_days.max(8)) * 86_400_000);
    if !ledger.has_weekly_snapshots_before(provider, scope_key, snap_cutoff)? {
        return Ok(());
    }
    let usage_since = usage_cutoff_ms(now_ms, cfg.usage_retention_days);
    let events =
        ledger.load_usage_events_scoped(Some(provider), Some(scope_key), Some(usage_since))?;
    if events.is_empty() {
        return Ok(());
    }
    let snapshots = ledger.load_quota_snapshots_scoped(Some(provider), Some(scope_key), None)?;
    if snapshots.is_empty() {
        return Ok(());
    }
    let account_period = current_account_period(provider, &snapshots, now_ms);
    let latest_wk = select_latest_account_snapshot(account_period, WindowKind::Weekly, now_ms);
    let archive_bucket_id = latest_wk
        .map(|s| s.bucket_id.as_str())
        .unwrap_or(match provider {
            ProviderId::Antigravity => "gemini-weekly",
            ProviderId::Codex => "codex",
        });
    let existing_cycles =
        ledger.load_weekly_cycles_scoped(provider, Some(scope_key), Some(archive_bucket_id), 64)?;
    let (active_cycle_start_ms, weekly_expired) = match latest_wk.and_then(|s| s.reset_at_ms) {
        Some(reset_ms) if reset_ms > 86_400_000 => {
            let (s, _) = align_quota_cycle(reset_ms, WEEKLY_MS, now_ms);
            (s, reset_ms <= now_ms)
        }
        _ => (now_ms, true),
    };
    let calcs = pricing.calculate_sorted(&events);
    let updates = collect_completed_fixed_cycle_archives(
        provider,
        archive_bucket_id,
        &snapshots,
        &events,
        &calcs,
        &existing_cycles,
        active_cycle_start_ms,
        weekly_expired,
        usage_since,
        now_ms,
    );
    ledger.persist_cycles(updates.iter().map(|row| (scope_key, row)))
}

/// Archives completed, expired, or superseded (early-reset) fixed-window weekly cycles present
/// in retained `quota_snapshots` + `usage_events`, never overwriting a higher-peak archive row.
#[allow(clippy::too_many_arguments)]
fn collect_completed_fixed_cycle_archives(
    provider: ProviderId,
    archive_bucket_id: &str,
    snapshots: &[QuotaSnapshot],
    events: &[UsageEvent],
    calcs: &[EventCostCalculation],
    existing_cycles: &[WeeklyCycleRecord],
    active_cycle_start_ms: i64,
    weekly_expired: bool,
    usage_retention_cutoff_ms: i64,
    now_ms: i64,
) -> Vec<WeeklyCycleRecord> {
    let weekly_snaps: Vec<&QuotaSnapshot> = snapshots
        .iter()
        .filter(|s| {
            s.window_kind == WindowKind::Weekly
                && s.bucket_kind == QuotaBucketKind::Account
                && s.bucket_id == archive_bucket_id
                && s.observed_at_ms <= now_ms
        })
        .collect();
    if weekly_snaps.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for segment in split_configuration_segments(&weekly_snaps) {
        let mode = window_mode_hint(&segment);
        let has_non_rolling_snap = segment.iter().any(|s| {
            s.reset_at_ms.is_some_and(|r| {
                (r - s.observed_at_ms - WEEKLY_MS).abs() > ROLLING_RESET_TOLERANCE_MS
            })
        });
        if mode == WindowModeHint::Rolling && !has_non_rolling_snap {
            continue;
        }
        let split_mode = if mode == WindowModeHint::Rolling {
            WindowModeHint::Unknown
        } else {
            mode
        };

        let epochs = split_quota_epochs(&segment, split_mode);
        let epoch_count = epochs.len();
        let mut last_rolling_obs_ms: Option<i64> = None;
        for (epoch_idx, epoch) in epochs.iter().enumerate() {
            if epoch
                .first()
                .is_some_and(|first| is_rolling_epoch(epoch, first.observed_at_ms))
            {
                last_rolling_obs_ms = epoch.iter().map(|s| s.observed_at_ms).max();
                continue;
            }
            let has_later_epoch = epoch_idx + 1 < epoch_count;
            let valid_snaps: Vec<&QuotaSnapshot> = epoch
                .iter()
                .copied()
                .filter(|s| {
                    s.reset_at_ms.is_some_and(|r| r > 86_400_000)
                        && s.used_percent
                            .is_some_and(|u| u.is_finite() && u > 0.0 && u <= 100.0)
                })
                .collect();
            // Anchor on the snapshot that reached the epoch's peak `used_percent` (tie-broken by
            // latest observation, then StructuredLog) so a mid-cycle drop (e.g. 50% -> 5%) can
            // NEVER pair `max_used_percent = 50%` with a 5%-inflated full-week valuation.
            let Some(&anchor_snap) = valid_snaps.iter().max_by(|a, b| {
                a.used_percent
                    .unwrap_or(0.0)
                    .total_cmp(&b.used_percent.unwrap_or(0.0))
                    .then_with(|| a.observed_at_ms.cmp(&b.observed_at_ms))
                    .then_with(|| {
                        (a.source_kind == QuotaSourceKind::StructuredLog)
                            .cmp(&(b.source_kind == QuotaSourceKind::StructuredLog))
                    })
            }) else {
                continue;
            };
            let reset_ms = anchor_snap.reset_at_ms.unwrap();
            let raw_start = reset_ms - WEEKLY_MS;
            if anchor_snap.observed_at_ms < raw_start
                || anchor_snap.observed_at_ms > reset_ms + 5 * 60_000
            {
                continue;
            }
            if !weekly_expired && (raw_start - active_cycle_start_ms).abs() <= 5 * 60_000 {
                continue;
            }
            let is_completed = has_later_epoch
                || reset_ms <= now_ms
                || (!weekly_expired && reset_ms <= active_cycle_start_ms + 5 * 60_000);
            if !is_completed {
                continue;
            }

            let mut plans = epoch
                .iter()
                .map(|s| normalize_plan_tier(s.plan_tier.as_deref()))
                .filter(|p| !p.is_empty());
            let epoch_plan_opt = match plans.next() {
                Some(first) if plans.all(|candidate| candidate == first) => Some(first),
                _ => None,
            };
            let epoch_plan_norm = normalize_plan_tier(epoch_plan_opt.as_deref());

            // Guard at epoch granularity only when the epoch itself looks rolling-shaped
            // (no fixed-window evidence and `reset_at ≈ observed_at + 7d`), so a same-plan switch
            // from rolling to fixed never drops subsequent fixed cycles whose snapshots occur near
            // an older rolling archive.
            let epoch_is_rolling_shaped = !has_fixed_window_evidence(epoch)
                && (reset_ms - anchor_snap.observed_at_ms - WEEKLY_MS).abs()
                    <= ROLLING_RESET_TOLERANCE_MS;
            let is_sole_unknown_epoch = split_mode == WindowModeHint::Unknown && epoch_count == 1;
            let follows_rolling_epoch = mode == WindowModeHint::Rolling
                && last_rolling_obs_ms
                    .is_some_and(|last_obs| anchor_snap.observed_at_ms <= last_obs + WEEKLY_MS);
            let epoch_covered_by_rolling = epoch_is_rolling_shaped
                && (follows_rolling_epoch
                    || existing_cycles.iter().any(|c| {
                        c.window_mode == "rolling"
                            && (epoch_plan_norm.is_empty()
                                || normalize_plan_tier(c.plan_tier.as_deref()) == epoch_plan_norm)
                            && anchor_snap.observed_at_ms >= c.cycle_start_ms
                            && (anchor_snap.observed_at_ms < c.cycle_end_ms
                                || (is_sole_unknown_epoch
                                    && anchor_snap.observed_at_ms < c.cycle_end_ms + WEEKLY_MS))
                    }));
            if epoch_covered_by_rolling {
                continue;
            }

            let existing = existing_cycles.iter().find(|c| {
                normalize_plan_tier(c.plan_tier.as_deref()) == epoch_plan_norm
                    && (c.cycle_start_ms - raw_start).abs() <= 5 * 60_000
            });
            let cycle_start_ms = existing.map_or(raw_start, |c| c.cycle_start_ms);
            // Skip cycles that straddle the usage retention cutoff: their early usage events have
            // already been pruned, so dividing partial usage by a full-cycle quota % would severely
            // understate inferred full-week capacity and poison the Anti-Nerf baseline.
            if cycle_start_ms < usage_retention_cutoff_ms {
                continue;
            }

            let nominal_end_ms = reset_ms;
            let latest_epoch_obs_ms = epoch
                .iter()
                .map(|s| s.observed_at_ms)
                .max()
                .unwrap_or(anchor_snap.observed_at_ms);
            let next_epoch_start_ms = has_later_epoch
                .then(|| {
                    epochs[epoch_idx + 1]
                        .iter()
                        .find_map(|s| {
                            s.reset_at_ms
                                .filter(|r| *r > 86_400_000)
                                .map(|r| r - WEEKLY_MS)
                        })
                        .or_else(|| epochs[epoch_idx + 1].iter().map(|s| s.observed_at_ms).min())
                })
                .flatten();
            let cycle_end_ms = match next_epoch_start_ms {
                Some(next_start)
                    if next_start > cycle_start_ms
                        && next_start < nominal_end_ms
                        && next_start >= latest_epoch_obs_ms =>
                {
                    next_start
                }
                _ => nominal_end_ms,
            };

            // A late observation still describes the old quota. Stop its usage at the reset.
            let observed_end = anchor_snap.observed_at_ms.saturating_add(1);
            let (agg, cycle_ev_indices) = aggregate_account_usage(
                events,
                calcs,
                Some(archive_bucket_id),
                cycle_start_ms..cycle_end_ms.min(observed_end),
            );
            let used_pct = anchor_snap.used_percent.unwrap();
            // A previously written row can shrink when the retained events reproduce the
            // old, unbounded sample exactly and show that it included post-reset usage.
            let repairs_reset_overrun = existing.is_some_and(|prev| {
                observed_end > cycle_end_ms
                    && prev.updated_at_ms == anchor_snap.observed_at_ms
                    && prev.max_used_percent == used_pct
                    && !agg.matches_cycle_usage(prev)
                    && aggregate_account_usage(
                        events,
                        calcs,
                        Some(archive_bucket_id),
                        cycle_start_ms..observed_end,
                    )
                    .0
                    .matches_cycle_usage(prev)
            });

            let used_input = agg.total_input();
            if used_input == 0 && !repairs_reset_overrun {
                continue;
            }
            let used_total = used_input.saturating_add(agg.output);
            let used_cost = agg.total_cost_usd;
            let cache_hit = agg.cache_hit_rate_pct();
            let models = summarize_cycle_models(provider, events, calcs, &cycle_ev_indices);

            if let Some(prev) = existing {
                if used_pct < prev.max_used_percent
                    || (used_input < prev.used_input_tokens && !repairs_reset_overrun)
                {
                    continue;
                }
                let missing_details = prev.used_total_tokens.is_none()
                    || prev.requests.is_none()
                    || (prev.models.is_empty() && !models.is_empty())
                    || prev.cycle_end_ms != cycle_end_ms
                    || prev.updated_at_ms > anchor_snap.observed_at_ms + 5 * 60_000;
                if !missing_details
                    && used_pct == prev.max_used_percent
                    && agg.matches_cycle_usage(prev)
                    && prev.models == models
                    && (used_cost - prev.used_cost_usd).abs() <= 1e-6
                {
                    continue;
                }
            }

            let inferred_usd = if used_cost > 0.0 {
                Some(used_cost * (100.0 / used_pct))
            } else {
                None
            };
            let inferred_input = if used_pct >= 1.0 && used_input > 0 {
                Some(((used_input as f64) * (100.0 / used_pct)).round() as u64)
            } else {
                None
            };
            let inferred_total = if used_pct >= 1.0 && used_total > 0 {
                Some(((used_total as f64) * (100.0 / used_pct)).round() as u64)
            } else {
                None
            };

            out.push(WeeklyCycleRecord {
                provider,
                bucket_id: archive_bucket_id.to_string(),
                cycle_start_ms,
                cycle_end_ms,
                max_used_percent: used_pct,
                used_input_tokens: used_input,
                used_total_tokens: Some(used_total),
                requests: Some(agg.requests),
                used_uncached_input_tokens: Some(agg.uncached_input),
                used_cache_read_tokens: Some(agg.cache_read),
                used_cache_write_tokens: Some(agg.cache_write),
                used_output_tokens: Some(agg.output),
                used_reasoning_tokens: Some(agg.reasoning),
                cache_hit_rate_pct: cache_hit,
                used_cost_usd: used_cost,
                inferred_full_week_usd: inferred_usd,
                inferred_full_week_input_tokens: inferred_input,
                inferred_full_week_total_tokens: inferred_total,
                models,
                updated_at_ms: anchor_snap.observed_at_ms,
                window_mode: "fixed".to_string(),
                plan_tier: epoch_plan_opt,
            });
        }
    }
    out
}

/// Fills atomic token counts and model mix on legacy archive rows when the raw
/// `usage_events` for that cycle still match the archived input token count exactly,
/// returning newly hydrated rows so `persist_archives` saves them permanently before retention prune.
fn hydrate_legacy_cycle_details(
    provider: ProviderId,
    cycles: &mut [WeeklyCycleRecord],
    primary_bucket_id: Option<&str>,
    events: &[UsageEvent],
    calcs: &[EventCostCalculation],
) -> Vec<WeeklyCycleRecord> {
    let mut persisted = Vec::new();
    for cycle in cycles.iter_mut() {
        let missing_tokens = missing_cycle_tokens(cycle);
        let missing_models = cycle.models.is_empty();
        if (!missing_tokens && !missing_models) || cycle.used_input_tokens == 0 {
            continue;
        }
        let end = cycle
            .cycle_end_ms
            .min(cycle.updated_at_ms.saturating_add(1));
        let (agg, indices) =
            aggregate_account_usage(events, calcs, primary_bucket_id, cycle.cycle_start_ms..end);
        if agg.matches_cycle_usage(cycle) {
            let mut changed = false;
            if missing_tokens {
                let total = agg.total_input().saturating_add(agg.output);
                cycle.used_total_tokens = Some(total);
                cycle.requests = Some(agg.requests);
                cycle.used_uncached_input_tokens = Some(agg.uncached_input);
                cycle.used_cache_read_tokens = Some(agg.cache_read);
                cycle.used_cache_write_tokens = Some(agg.cache_write);
                cycle.used_output_tokens = Some(agg.output);
                cycle.used_reasoning_tokens = Some(agg.reasoning);
                if cycle.inferred_full_week_total_tokens.is_none() && cycle.max_used_percent >= 1.0
                {
                    cycle.inferred_full_week_total_tokens =
                        Some(((total as f64) * (100.0 / cycle.max_used_percent)).round() as u64);
                }
                changed = true;
            }
            // Only hydrate per-model cost breakdowns when current pricing agrees with the archived
            // `used_cost_usd` total; otherwise we would permanently persist contradictory totals
            // (e.g. cycle total $42 with sole model 100% = $8).
            let cost_tol = (cycle.used_cost_usd.abs() * 0.01).max(0.01);
            let costs_match = (agg.total_cost_usd - cycle.used_cost_usd).abs() <= cost_tol;
            if missing_models && costs_match {
                let models = summarize_cycle_models(provider, events, calcs, &indices);
                if !models.is_empty() {
                    cycle.models = models;
                    changed = true;
                }
            }
            if changed {
                persisted.push(cycle.clone());
            }
        }
    }
    persisted
}

fn summarize_cycle_models(
    provider: ProviderId,
    events: &[UsageEvent],
    calcs: &[EventCostCalculation],
    indices: &[usize],
) -> Vec<WeeklyCycleModelShare> {
    if indices.is_empty() {
        return Vec::new();
    }
    struct ModelAcc {
        model_id: String,
        display_name: String,
        service_tier: ServiceTier,
        requests: u64,
        total_tokens: u64,
        cost_usd: f64,
    }
    let mut groups: HashMap<(&str, ServiceTier), ModelAcc> = HashMap::new();
    let mut total_cost = 0.0f64;
    let mut total_tokens_all = 0u64;
    for &idx in indices {
        let ev = &events[idx];
        let calc = &calcs[idx];
        let tier = if provider == ProviderId::Antigravity {
            ServiceTier::Standard
        } else {
            ev.service_tier
        };
        let ev_tokens = ev.total_tokens();
        total_cost += calc.total_usd;
        total_tokens_all = total_tokens_all.saturating_add(ev_tokens);
        let entry = groups.entry((&ev.model, tier)).or_insert_with(|| ModelAcc {
            model_id: ev.model.clone(),
            display_name: calc
                .resolved
                .as_ref()
                .map(|p| &p.display_name)
                .unwrap_or(&ev.model)
                .clone(),
            service_tier: tier,
            requests: 0,
            total_tokens: 0,
            cost_usd: 0.0,
        });
        entry.requests += 1;
        entry.total_tokens = entry.total_tokens.saturating_add(ev_tokens);
        entry.cost_usd += calc.total_usd;
    }
    let mut rows: Vec<WeeklyCycleModelShare> = groups
        .into_values()
        .map(|g| WeeklyCycleModelShare {
            model_id: g.model_id,
            display_name: g.display_name,
            service_tier: g.service_tier,
            requests: g.requests,
            total_tokens: g.total_tokens,
            cost_usd: g.cost_usd,
            cost_share_pct: if total_cost > 1e-9 {
                (g.cost_usd / total_cost) * 100.0
            } else {
                0.0
            },
            token_share_pct: if total_tokens_all > 0 {
                (g.total_tokens as f64 / total_tokens_all as f64) * 100.0
            } else {
                0.0
            },
        })
        .collect();
    rows.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    rows.truncate(8);
    rows
}

fn ranked_sessions(
    sessions: &[SessionSummaryView],
    compare: impl Fn(&SessionSummaryView, &SessionSummaryView) -> std::cmp::Ordering,
) -> Vec<SessionSummaryView> {
    let mut ranked: Vec<_> = sessions.iter().collect();
    let order = |a: &&SessionSummaryView, b: &&SessionSummaryView| {
        compare(a, b)
            .then_with(|| b.last_at_ms.cmp(&a.last_at_ms))
            .then_with(|| a.session_id.cmp(&b.session_id))
    };
    if ranked.len() > 50 {
        ranked.select_nth_unstable_by(50, order);
        ranked.truncate(50);
    }
    ranked.sort_unstable_by(order);
    ranked.into_iter().cloned().collect()
}

fn build_tps_timelines(
    provider: ProviderId,
    week: &[&UsageEvent],
    rolling: &[&UsageEvent],
    primary: &AntiThrottleView,
    now_ms: i64,
    cfg: &AppConfig,
) -> Vec<AntiThrottleView> {
    let mut groups = HashMap::new();
    for (events, in_week) in [(week, true), (rolling, false)] {
        for &event in events {
            let tier = if provider == ProviderId::Antigravity {
                ServiceTier::Standard
            } else {
                event.service_tier
            };
            let (cycle, history): &mut (Vec<_>, Vec<_>) =
                groups.entry((event.model.as_str(), tier)).or_default();
            if in_week {
                cycle.push(event);
            } else {
                history.push(event);
            }
        }
    }
    let mut timelines: Vec<_> = groups
        .into_iter()
        .map(|((model, tier), (cycle, history))| {
            if model == primary.primary_model && tier == primary.service_tier {
                primary.clone()
            } else {
                compute_anti_throttle(
                    provider,
                    model,
                    tier,
                    &cycle,
                    &history,
                    now_ms,
                    cfg.alerts.throttle_drop_pct,
                    cfg.alerts.throttle_consecutive_samples,
                )
            }
        })
        .collect();
    timelines.sort_unstable_by(|a, b| {
        a.primary_model
            .cmp(&b.primary_model)
            .then_with(|| a.service_tier.label().cmp(b.service_tier.label()))
    });
    timelines
}

fn missing_cycle_tokens(cycle: &WeeklyCycleRecord) -> bool {
    cycle.used_total_tokens.is_none()
        || cycle.requests.is_none()
        || cycle.used_uncached_input_tokens.is_none()
        || cycle.used_cache_read_tokens.is_none()
        || cycle.used_cache_write_tokens.is_none()
        || cycle.used_output_tokens.is_none()
        || cycle.used_reasoning_tokens.is_none()
}

struct SessionAcc {
    source: String,
    title: Option<String>,
    first_at_ms: i64,
    last_at_ms: i64,
    model_counts: HashMap<String, u64>,
    agg: AggAcc,
}

fn event_belongs_to_account(ev: &UsageEvent, primary_bucket_id: Option<&str>) -> bool {
    if ev.provider == ProviderId::Antigravity || ev.limit_ids.is_empty() {
        return true;
    }
    let Some(target) = primary_bucket_id else {
        return true;
    };
    let account = |id: &str| id.eq_ignore_ascii_case("codex") || id.eq_ignore_ascii_case("premium");
    let target_is_account = account(target);
    ev.limit_ids
        .iter()
        .any(|id| id.eq_ignore_ascii_case(target) || (target_is_account && account(id)))
}

fn build_quota_card(
    snap: &QuotaSnapshot,
    all_snapshots: &[QuotaSnapshot],
    window_mode: &str,
    now_ms: i64,
) -> QuotaCardView {
    let expired = snap
        .reset_at_ms
        .is_some_and(|r| r > 86_400_000 && r <= now_ms);
    let stale = now_ms - snap.observed_at_ms > SNAPSHOT_FRESHNESS_MS;
    let freshness = if expired {
        FreshnessState::Expired
    } else if stale {
        FreshnessState::Stale
    } else {
        FreshnessState::Live
    };

    let reset_in_secs = snap
        .reset_at_ms
        .filter(|r| *r > 86_400_000)
        .map(|r| (r - now_ms) / 1_000);
    let label = snap
        .bucket_label
        .clone()
        .unwrap_or_else(|| match snap.window_kind {
            WindowKind::FiveHour => "5 小时额度".to_string(),
            WindowKind::Weekly => "周额度".to_string(),
            WindowKind::Other => snap.bucket_id.clone(),
        });
    let forecast = compute_quota_forecast(snap, all_snapshots, now_ms);

    QuotaCardView {
        bucket_id: snap.bucket_id.clone(),
        label,
        window_kind: snap.window_kind,
        window_duration_mins: snap.window_duration_mins,
        remaining_percent: snap.remaining_percent(),
        used_percent: snap.used_percent,
        reset_at_ms: snap.reset_at_ms.filter(|r| *r > 86_400_000),
        reset_in_secs,
        observed_at_ms: Some(snap.observed_at_ms),
        freshness,
        is_estimated: false,
        is_idle_full: snap.is_idle_full(),
        disabled: snap.disabled,
        window_mode: window_mode.to_string(),
        forecast,
    }
}

fn offline_five_hour_card(used_usd: f64, cfg: &AppConfig, now_ms: i64) -> QuotaCardView {
    build_offline_estimated_card(
        "offline-5h",
        "5 小时额度 (离线预算估算)",
        WindowKind::FiveHour,
        used_usd,
        cfg.antigravity.fallback_five_hour_budget_usd(),
        None,
        now_ms,
    )
}

fn build_offline_estimated_card(
    bucket_id: &str,
    label: &str,
    window_kind: WindowKind,
    used_usd: f64,
    budget_usd: f64,
    reset_at_ms: Option<i64>,
    now_ms: i64,
) -> QuotaCardView {
    let used_pct = if budget_usd > 0.0 {
        ((used_usd / budget_usd) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let rem_pct = (100.0 - used_pct).clamp(0.0, 100.0);
    QuotaCardView {
        bucket_id: bucket_id.to_string(),
        label: label.to_string(),
        window_kind,
        window_duration_mins: Some(match window_kind {
            WindowKind::FiveHour => 300,
            WindowKind::Weekly => 10_080,
            WindowKind::Other => 0,
        }),
        remaining_percent: Some(rem_pct),
        used_percent: Some(used_pct),
        reset_at_ms,
        reset_in_secs: reset_at_ms.map(|reset| ((reset - now_ms) / 1_000).max(0)),
        observed_at_ms: Some(now_ms),
        freshness: FreshnessState::OfflineEstimated,
        is_estimated: true,
        is_idle_full: false,
        disabled: false,
        window_mode: "offline-budget".to_string(),
        forecast: ForecastView {
            status: ForecastStatus::Unavailable,
            percentage_points_per_hour: None,
            estimated_exhausted_at_ms: None,
            sample_count: 0,
            observed_duration_ms: 0,
            percentage_point_change: None,
            lookback_ms: 0,
            insufficient_reason: Some("offline".to_string()),
            last_estimate: None,
            summary_text: format!(
                "离线参考上限 ${budget_usd:.0}（配置 statusLine 后可同步官方实时额度）"
            ),
        },
    }
}

// All four windows use the same chronological 7-day sample baseline.
fn rolling_tps_baselines(
    provider: ProviderId,
    rolling_7d_events: &[&UsageEvent],
    tail_n: usize,
) -> HashMap<(String, ServiceTier), f64> {
    let mut base_tps_samples = HashMap::new();
    for event in rolling_7d_events {
        if let Some(sample) = event.primary_tps_sample() {
            let tier = if provider == ProviderId::Antigravity {
                ServiceTier::Standard
            } else {
                event.service_tier
            };
            base_tps_samples
                .entry((event.model.as_str(), tier))
                .or_insert_with(Vec::new)
                .push(sample);
        }
    }
    base_tps_samples
        .into_iter()
        .filter_map(|((model, tier), pts)| {
            let len = if pts.len() > tail_n {
                pts.len() - tail_n
            } else {
                pts.len()
            };
            weighted_tps(pts.into_iter().take(len)).map(|value| ((model.to_owned(), tier), value))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn build_model_breakdowns(
    provider: ProviderId,
    events: &[UsageEvent],
    calcs: &[EventCostCalculation],
    indices: impl IntoIterator<Item = usize>,
    baselines: &HashMap<(String, ServiceTier), f64>,
    window_total_usd: f64,
    usd_to_cny: f64,
    cfg: &AppConfig,
) -> Vec<ModelBreakdownView> {
    struct ModelGroup<'a> {
        model_id: String,
        normalized_model: Option<String>,
        display_name: String,
        vendor: String,
        service_tier: ServiceTier,
        pricing_source: String,
        agg: AggAcc,
        periods: HashMap<&'a str, PricePeriodSummaryView>,
        tps_samples: VecDeque<(i64, u64, f64)>,
    }

    // The sparkline needs ten points and throttling only inspects the tail.
    let tail_n = cfg.alerts.throttle_consecutive_samples.max(1);
    let mut groups: HashMap<(&str, ServiceTier), ModelGroup> = HashMap::new();
    for idx in indices {
        let ev = &events[idx];
        let calc = &calcs[idx];
        let tier = if provider == ProviderId::Antigravity {
            ServiceTier::Standard
        } else {
            ev.service_tier
        };
        let key = (ev.model.as_str(), tier);
        let group = groups.entry(key).or_insert_with(|| {
            let (norm, disp, vend, src) = match &calc.resolved {
                Some(p) => (
                    Some(p.normalized_model.clone()),
                    p.display_name.clone(),
                    p.vendor.clone(),
                    p.source.clone(),
                ),
                None => (
                    None,
                    ev.model.clone(),
                    "Unknown".to_string(),
                    "unpriced".to_string(),
                ),
            };
            ModelGroup {
                model_id: ev.model.clone(),
                normalized_model: norm,
                display_name: disp,
                vendor: vend,
                service_tier: tier,
                pricing_source: src,
                agg: AggAcc::default(),
                periods: HashMap::new(),
                tps_samples: VecDeque::new(),
            }
        });
        group.agg.add(ev, calc);
        if let Some((toks, secs)) = ev.primary_tps_sample() {
            if group.tps_samples.len() == tail_n.max(10) {
                group.tps_samples.pop_front();
            }
            group.tps_samples.push_back((ev.timestamp_ms, toks, secs));
        }
        if let Some(ref p) = calc.resolved {
            let entry = group
                .periods
                .entry(&p.version)
                .or_insert_with(|| PricePeriodSummaryView {
                    version: p.version.clone(),
                    service_tier: p.service_tier,
                    effective_from_ms: p.effective_from_ms,
                    effective_to_ms: p.effective_to_ms,
                    input_per_m: p.input_per_m,
                    cache_read_per_m: p.cache_read_per_m,
                    cache_write_per_m: p.cache_write_per_m,
                    output_per_m: p.output_per_m,
                    requests: 0,
                    equivalent_usd: 0.0,
                });
            entry.requests += 1;
            entry.equivalent_usd += calc.total_usd;
        }
    }

    let mut rows: Vec<ModelBreakdownView> = groups
        .into_values()
        .map(|g| {
            let stats = g.agg.finish(usd_to_cny);
            let share = if window_total_usd > 1e-9 {
                (stats.total_cost_usd / window_total_usd) * 100.0
            } else {
                0.0
            };
            let baseline_7d_tps = baselines
                .get(&(g.model_id.clone(), g.service_tier))
                .copied();
            let mut sparkline: Vec<_> = g
                .tps_samples
                .into_iter()
                .map(|(timestamp_ms, tokens, seconds)| TpsSamplePoint {
                    timestamp_ms,
                    model: g.model_id.clone(),
                    service_tier: g.service_tier,
                    tps: tokens as f64 / seconds,
                    output_tokens: tokens,
                    duration_secs: seconds,
                })
                .collect();
            let throttle_status = crate::forecast::evaluate_throttle_status(
                &sparkline,
                baseline_7d_tps,
                cfg.alerts.throttle_drop_pct,
                tail_n,
            );
            sparkline.drain(..sparkline.len().saturating_sub(10));
            let mut periods: Vec<PricePeriodSummaryView> = g.periods.into_values().collect();
            periods.sort_by_key(|p| p.effective_from_ms.unwrap_or(i64::MIN));
            ModelBreakdownView {
                model_id: g.model_id,
                normalized_model: g.normalized_model,
                display_name: g.display_name,
                vendor: g.vendor,
                service_tier: g.service_tier,
                pricing_source: g.pricing_source,
                cost_share_pct: share,
                stats,
                price_periods: periods,
                recent_sparkline: sparkline,
                baseline_7d_tps,
                throttle_status,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.stats
            .total_cost_usd
            .total_cmp(&a.stats.total_cost_usd)
            .then_with(|| b.stats.total_input_tokens.cmp(&a.stats.total_input_tokens))
    });
    rows
}

fn select_primary_model(
    provider: ProviderId,
    models_week: &[ModelBreakdownView],
    models_7d: &[ModelBreakdownView],
) -> (String, ServiceTier) {
    let source = if !models_week.is_empty() {
        models_week
    } else {
        models_7d
    };
    let filtered: Vec<&ModelBreakdownView> = source
        .iter()
        .filter(|m| m.model_id != "codex-auto-review")
        .collect();
    let best = match provider {
        ProviderId::Codex => filtered
            .into_iter()
            .max_by_key(|m| m.stats.total_input_tokens),
        ProviderId::Antigravity => filtered.into_iter().max_by(|a, b| {
            a.stats
                .total_cost_usd
                .total_cmp(&b.stats.total_cost_usd)
                .then_with(|| a.stats.total_tokens.cmp(&b.stats.total_tokens))
        }),
    };
    match best {
        Some(m) => (m.model_id.clone(), m.service_tier),
        None => ("—".to_string(), ServiceTier::Standard),
    }
}

fn build_combined_summary(providers: &[ProviderView], usd_to_cny: f64) -> CombinedSummaryView {
    let mut weekly_usd = 0.0;
    let mut today_usd = 0.0;
    let mut rolling_7d_usd = 0.0;
    let mut sub_monthly_usd = 0.0;
    let mut cache_savings_usd = 0.0;
    let mut total_cache_read = 0u64;
    let mut total_uncached_in = 0u64;
    let mut daily_combined: BTreeMap<String, (f64, f64, u64)> = BTreeMap::new();

    for p in providers {
        if !p.enabled {
            continue;
        }
        weekly_usd += p.windows.this_week.total_cost_usd;
        today_usd += p.windows.today.total_cost_usd;
        rolling_7d_usd += p.windows.rolling_7d.total_cost_usd;
        sub_monthly_usd += p.subscription_monthly_usd;
        cache_savings_usd += p.windows.this_week.cache_savings_usd;
        total_cache_read = total_cache_read.saturating_add(p.windows.this_week.cache_read_tokens);
        total_uncached_in =
            total_uncached_in.saturating_add(p.windows.this_week.uncached_input_tokens);

        for d in &p.daily {
            let entry = daily_combined.entry(d.date.clone()).or_default();
            match p.provider {
                ProviderId::Antigravity => entry.0 += d.cost_usd,
                ProviderId::Codex => entry.1 += d.cost_usd,
            }
            entry.2 = entry.2.saturating_add(d.total_tokens);
        }
    }

    let monthly_projected_usd = (rolling_7d_usd / 7.0) * 30.0;
    let roi_multiplier = if sub_monthly_usd > 0.01 {
        Some(monthly_projected_usd / sub_monthly_usd)
    } else {
        None
    };
    let hit_denom = total_cache_read.saturating_add(total_uncached_in);
    let overall_cache_hit_rate_pct = if hit_denom == 0 {
        0.0
    } else {
        (total_cache_read as f64 / hit_denom as f64) * 100.0
    };

    let combined_daily: Vec<CombinedDailyPoint> = daily_combined
        .into_iter()
        .map(|(date, (agy, cdx, toks))| CombinedDailyPoint {
            date,
            antigravity_usd: agy,
            codex_usd: cdx,
            total_usd: agy + cdx,
            total_tokens: toks,
        })
        .collect();

    CombinedSummaryView {
        weekly_cost_usd: weekly_usd,
        weekly_cost_cny: weekly_usd * usd_to_cny,
        today_cost_usd: today_usd,
        today_cost_cny: today_usd * usd_to_cny,
        monthly_projected_usd,
        monthly_projected_cny: monthly_projected_usd * usd_to_cny,
        combined_subscription_monthly_usd: sub_monthly_usd,
        roi_multiplier,
        total_cache_savings_usd: cache_savings_usd,
        total_cache_savings_cny: cache_savings_usd * usd_to_cny,
        overall_cache_hit_rate_pct,
        combined_daily,
    }
}

pub fn build_pill_snapshot(vm: &DashboardViewModel) -> PillSnapshot {
    let mut badges = Vec::new();
    let mut tooltip_parts = Vec::new();

    for p in &vm.providers {
        if !p.enabled {
            continue;
        }
        let short_label = match p.provider {
            ProviderId::Antigravity => "AGY",
            ProviderId::Codex => "CDX",
        };
        let chosen = choose_pill_card(
            p.five_hour_quota.as_ref(),
            p.weekly_quota.as_ref(),
            vm.generated_at_ms,
        );
        let (rem_pct, win_label, reset_secs, tone, alerting) = match chosen {
            Some(card) => {
                let win_lbl = match card.window_kind {
                    WindowKind::FiveHour => "5h",
                    WindowKind::Weekly => "周",
                    WindowKind::Other => "额",
                };
                let rem = card.remaining_percent;
                let early_exhaust = card.forecast.status == ForecastStatus::Estimated;
                let throttled = p.anti_throttle.status == ThrottleStatus::Throttled;
                let tone = match card.freshness {
                    FreshnessState::Expired | FreshnessState::Stale => PillHealthTone::Stale,
                    FreshnessState::Empty => PillHealthTone::Empty,
                    FreshnessState::Live | FreshnessState::OfflineEstimated => {
                        if rem.is_some_and(|r| r <= 15.0) || early_exhaust {
                            PillHealthTone::Danger
                        } else if rem.is_some_and(|r| r <= 40.0) || throttled {
                            PillHealthTone::Warning
                        } else {
                            PillHealthTone::Good
                        }
                    }
                };
                let is_alert = matches!(tone, PillHealthTone::Danger) || throttled;
                (rem, win_lbl, card.reset_in_secs, tone, is_alert)
            }
            None => (None, "—", None, PillHealthTone::Empty, false),
        };

        let s5 = p
            .five_hour_quota
            .as_ref()
            .and_then(|c| c.remaining_percent)
            .map(|r| format!("{r:.0}%"))
            .unwrap_or_else(|| "—".to_string());
        let sw = p
            .weekly_quota
            .as_ref()
            .and_then(|c| c.remaining_percent)
            .map(|r| format!("{r:.0}%"))
            .unwrap_or_else(|| "—".to_string());
        if p.weekly_quota_only {
            tooltip_parts.push(format!("{short_label} 周:{sw}"));
        } else {
            tooltip_parts.push(format!("{short_label} 5h:{s5} 周:{sw}"));
        }

        badges.push(PillProviderBadge {
            provider: p.provider,
            short_label: short_label.to_string(),
            remaining_percent: rem_pct,
            window_label: win_label.to_string(),
            reset_in_secs: reset_secs,
            reset_at_ms: chosen.and_then(|card| card.reset_at_ms),
            freshness: chosen.map_or(FreshnessState::Empty, |card| card.freshness),
            last_tps: p.anti_throttle.last_tps,
            last_tps_at_ms: p.anti_throttle.last_tps_at_ms,
            throttle_status: p.anti_throttle.status,
            tone,
            is_alerting: alerting,
        });
    }

    let tooltip_text = format!(
        "{} · 本周 ${:.1} (¥{:.0})",
        tooltip_parts.join(" | "),
        vm.combined.weekly_cost_usd,
        vm.combined.weekly_cost_cny
    );

    PillSnapshot {
        revision: vm.revision,
        generated_at_ms: vm.generated_at_ms,
        currency: vm.currency,
        weekly_total_usd: vm.combined.weekly_cost_usd,
        weekly_total_cny: vm.combined.weekly_cost_cny,
        providers: badges,
        tooltip_text,
    }
}

fn choose_pill_card<'a>(
    five_h: Option<&'a QuotaCardView>,
    weekly: Option<&'a QuotaCardView>,
    now_ms: i64,
) -> Option<&'a QuotaCardView> {
    [five_h, weekly]
        .into_iter()
        .flatten()
        .filter_map(|card| {
            if card.disabled || card.reset_at_ms.is_some_and(|reset| reset <= now_ms) {
                return None;
            }
            let priority = match card.freshness {
                FreshnessState::Live => 0u8,
                FreshnessState::Stale => 1,
                FreshnessState::OfflineEstimated => 2,
                FreshnessState::Expired | FreshnessState::Empty => return None,
            };
            let remaining = card.remaining_percent?;
            Some((priority, remaining, card))
        })
        .min_by(
            |(left_priority, left_remaining, _), (right_priority, right_remaining, _)| {
                left_priority
                    .cmp(right_priority)
                    .then_with(|| left_remaining.total_cmp(right_remaining))
            },
        )
        .map(|(_, _, card)| card)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_chooses_the_lowest_eligible_quota_in_order_of_freshness() {
        use FreshnessState::{Expired, Live, OfflineEstimated, Stale};
        use WindowKind::{FiveHour, Weekly};

        let now_ms = 100_000_000;
        let card = |window_kind, (freshness, remaining_percent)| QuotaCardView {
            freshness,
            remaining_percent,
            is_estimated: freshness == OfflineEstimated,
            ..build_offline_estimated_card("fixture", "", window_kind, 0.0, 100.0, None, now_ms)
        };
        for (five_h, weekly, expected) in [
            ((Live, Some(75.0)), (Live, Some(25.0)), Some(Weekly)),
            ((Live, Some(25.0)), (Live, Some(25.0)), Some(FiveHour)),
            ((Stale, Some(5.0)), (Live, Some(75.0)), Some(Weekly)),
            (
                (OfflineEstimated, Some(5.0)),
                (Stale, Some(75.0)),
                Some(Weekly),
            ),
            ((Expired, Some(0.0)), (Stale, Some(50.0)), Some(Weekly)),
            ((Live, None), (Live, Some(100.0)), Some(Weekly)),
            ((Expired, Some(0.0)), (Live, None), None),
            (
                (Expired, Some(0.0)),
                (OfflineEstimated, Some(42.0)),
                Some(Weekly),
            ),
        ] {
            let five_h = card(FiveHour, five_h);
            let weekly = card(Weekly, weekly);
            let chosen = choose_pill_card(Some(&five_h), Some(&weekly), now_ms);
            assert_eq!(chosen.map(|quota| quota.window_kind), expected);
        }

        let mut five_h = card(FiveHour, (Live, Some(0.0)));
        five_h.reset_at_ms = Some(now_ms);
        assert!(choose_pill_card(Some(&five_h), None, now_ms).is_none());
        five_h.reset_at_ms = None;
        five_h.disabled = true;
        assert!(choose_pill_card(Some(&five_h), None, now_ms).is_none());
    }
}
