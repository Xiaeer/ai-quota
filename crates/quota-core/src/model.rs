use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    #[default]
    Antigravity,
    Codex,
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderId::Antigravity => "antigravity",
            ProviderId::Codex => "codex",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ProviderId::Antigravity => "Antigravity",
            ProviderId::Codex => "Codex",
        }
    }

    pub fn from_db(s: &str) -> Option<Self> {
        match s {
            "antigravity" => Some(ProviderId::Antigravity),
            "codex" => Some(ProviderId::Codex),
            _ => None,
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceTier {
    #[default]
    Standard,
    Fast,
    Flex,
    Ultrafast,
    Unknown,
}

impl ServiceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceTier::Standard => "standard",
            ServiceTier::Fast => "fast",
            ServiceTier::Flex => "flex",
            ServiceTier::Ultrafast => "ultrafast",
            ServiceTier::Unknown => "unknown",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ServiceTier::Standard => "Standard",
            ServiceTier::Fast => "Fast",
            ServiceTier::Flex => "Flex",
            ServiceTier::Ultrafast => "Ultrafast",
            ServiceTier::Unknown => "Unknown",
        }
    }

    pub fn parse_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "standard" => ServiceTier::Standard,
            "fast" | "priority" => ServiceTier::Fast,
            "flex" => ServiceTier::Flex,
            "ultrafast" => ServiceTier::Ultrafast,
            _ => ServiceTier::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    FiveHour,
    Weekly,
    Other,
}

impl WindowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowKind::FiveHour => "five_hour",
            WindowKind::Weekly => "weekly",
            WindowKind::Other => "other",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "five_hour" => WindowKind::FiveHour,
            "weekly" => WindowKind::Weekly,
            _ => WindowKind::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuotaBucketKind {
    Account,
    Model,
    Other,
}

impl QuotaBucketKind {
    pub fn as_str(self) -> &'static str {
        match self {
            QuotaBucketKind::Account => "account",
            QuotaBucketKind::Model => "model",
            QuotaBucketKind::Other => "other",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "account" => QuotaBucketKind::Account,
            "model" => QuotaBucketKind::Model,
            _ => QuotaBucketKind::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuotaSourceKind {
    Statusline,
    Rollout,
    StructuredLog,
}

impl QuotaSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            QuotaSourceKind::Statusline => "statusline",
            QuotaSourceKind::Rollout => "rollout",
            QuotaSourceKind::StructuredLog => "structured-log",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "statusline" => QuotaSourceKind::Statusline,
            "structured-log" => QuotaSourceKind::StructuredLog,
            _ => QuotaSourceKind::Rollout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CurrencyMode {
    #[default]
    Both,
    Usd,
    Cny,
}

/// Normalized atomic token usage event.
/// Input categories (`uncached_input_tokens`, `cache_read_tokens`, `cache_write_tokens`)
/// are strictly disjoint across all providers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageEvent {
    pub id: String,
    pub provider: ProviderId,
    pub source: String,
    pub session_id: String,
    pub session_title: Option<String>,
    pub timestamp_ms: i64,
    pub model: String,
    pub service_tier: ServiceTier,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Total output tokens (inclusive of reasoning_tokens).
    pub output_tokens: u64,
    /// Subset of output_tokens used for reasoning (0 when not reported separately).
    pub reasoning_tokens: u64,
    /// End-to-end request generation duration in milliseconds (excludes tool runtime).
    pub duration_ms: Option<f64>,
    /// Output-item timing duration in milliseconds (primary denominator for output TPS).
    pub output_duration_ms: Option<f64>,
    pub response_end_ms: Option<i64>,
    pub response_received_at_ms: Option<i64>,
    pub limit_ids: Vec<String>,
    pub source_path: String,
    pub source_line: u64,
}

impl UsageEvent {
    pub fn total_input_tokens(&self) -> u64 {
        self.uncached_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn total_tokens(&self) -> u64 {
        self.total_input_tokens().saturating_add(self.output_tokens)
    }

    pub fn non_reasoning_output_tokens(&self) -> u64 {
        self.output_tokens.saturating_sub(self.reasoning_tokens)
    }

    /// Returns `(tokens, duration_secs)` for primary output TPS measurement.
    pub fn primary_tps_sample(&self) -> Option<(u64, f64)> {
        let dur_ms = self.output_duration_ms?;
        if !dur_ms.is_finite() || dur_ms <= 0.0 {
            return None;
        }
        let tokens = match self.provider {
            ProviderId::Codex => self.non_reasoning_output_tokens(),
            ProviderId::Antigravity => self.output_tokens,
        };
        if tokens == 0 {
            return None;
        }
        Some((tokens, dur_ms / 1_000.0))
    }
}

pub(crate) fn cache_hit_rate_pct(uncached_input: u64, cache_read: u64) -> f64 {
    let input = uncached_input.saturating_add(cache_read);
    if input == 0 {
        0.0
    } else {
        (cache_read as f64 / input as f64) * 100.0
    }
}

/// Unified quota observation persisted in SQLite for both Antigravity and Codex.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSnapshot {
    pub id: String,
    pub provider: ProviderId,
    pub bucket_id: String,
    pub bucket_label: Option<String>,
    pub bucket_kind: QuotaBucketKind,
    pub source_kind: QuotaSourceKind,
    pub is_account_primary: bool,
    pub plan_tier: Option<String>,
    pub window_kind: WindowKind,
    pub window_duration_mins: Option<i64>,
    pub used_percent: Option<f64>,
    pub reset_at_ms: Option<i64>,
    pub disabled: bool,
    pub observed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

impl QuotaSnapshot {
    pub fn remaining_percent(&self) -> Option<f64> {
        let used = self.used_percent?;
        if !used.is_finite() || !(0.0..=100.0).contains(&used) {
            return None;
        }
        Some((100.0 - used).clamp(0.0, 100.0))
    }

    pub fn is_idle_full(&self) -> bool {
        let used_zero = self.used_percent.is_some_and(|u| u <= 0.1);
        let no_reset = self.reset_at_ms.is_none_or(|ms| ms <= 86_400_000);
        !self.disabled && used_zero && no_reset
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyCycleModelShare {
    pub model_id: String,
    pub display_name: String,
    pub service_tier: ServiceTier,
    pub requests: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub cost_share_pct: f64,
    pub token_share_pct: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyCycleRecord {
    pub provider: ProviderId,
    pub bucket_id: String,
    pub cycle_start_ms: i64,
    pub cycle_end_ms: i64,
    pub max_used_percent: f64,
    pub used_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_uncached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_reasoning_tokens: Option<u64>,
    pub cache_hit_rate_pct: f64,
    pub used_cost_usd: f64,
    pub inferred_full_week_usd: Option<f64>,
    pub inferred_full_week_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred_full_week_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<WeeklyCycleModelShare>,
    pub updated_at_ms: i64,
    #[serde(default = "default_cycle_window_mode")]
    pub window_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
}

fn default_cycle_window_mode() -> String {
    "fixed".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanCheckpoint {
    pub key: String,
    pub provider: ProviderId,
    pub file_identity: String,
    pub mtime_ms: i64,
    pub byte_offset: u64,
    pub line_number: u64,
    pub parser_state_json: Option<String>,
    pub updated_at_ms: i64,
}

// ============================================================================
// ViewModels shared across Tauri IPC, Axum HTTP/SSE, and CLI --json
// ============================================================================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FreshnessState {
    Live,
    Stale,
    Expired,
    OfflineEstimated,
    #[default]
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForecastStatus {
    Estimated,
    ResetsFirst,
    InsufficientData,
    NoConsumption,
    Stale,
    Expired,
    Exhausted,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastEstimateSnapshot {
    pub percentage_points_per_hour: f64,
    pub estimated_exhausted_at_ms: i64,
    pub observed_at_ms: i64,
    pub sample_count: usize,
    pub observed_duration_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastView {
    pub status: ForecastStatus,
    pub percentage_points_per_hour: Option<f64>,
    pub estimated_exhausted_at_ms: Option<i64>,
    pub sample_count: usize,
    pub observed_duration_ms: i64,
    pub percentage_point_change: Option<f64>,
    pub lookback_ms: i64,
    pub insufficient_reason: Option<String>,
    pub last_estimate: Option<ForecastEstimateSnapshot>,
    pub summary_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCardView {
    pub bucket_id: String,
    pub label: String,
    pub window_kind: WindowKind,
    pub window_duration_mins: Option<i64>,
    pub remaining_percent: Option<f64>,
    pub used_percent: Option<f64>,
    pub reset_at_ms: Option<i64>,
    pub reset_in_secs: Option<i64>,
    pub observed_at_ms: Option<i64>,
    pub freshness: FreshnessState,
    pub is_estimated: bool,
    pub is_idle_full: bool,
    pub disabled: bool,
    pub window_mode: String,
    pub forecast: ForecastView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapacityConfidence {
    Reliable,
    LowSample,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityEstimateView {
    pub used_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_hit_rate_pct: f64,
    pub inferred_full_week_input_tokens: Option<u64>,
    pub inferred_remaining_input_tokens: Option<u64>,
    pub confidence: CapacityConfidence,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AntiNerfStatus {
    Normal,
    Tightening,
    Generous,
    Insufficient,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyCyclePoint {
    pub cycle_start_ms: i64,
    pub cycle_end_ms: i64,
    pub label: String,
    pub max_used_percent: f64,
    pub used_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_uncached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_reasoning_tokens: Option<u64>,
    pub cache_hit_rate_pct: f64,
    pub used_cost_usd: f64,
    pub inferred_full_week_usd: Option<f64>,
    pub inferred_full_week_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred_full_week_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<WeeklyCycleModelShare>,
    #[serde(default)]
    pub is_current: bool,
    /// Only cycles on the active weekly plan can be compared with its baseline.
    #[serde(default)]
    pub is_current_plan: bool,
    #[serde(default = "default_cycle_window_mode")]
    pub window_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntiNerfView {
    pub used_cycle_usd: f64,
    pub used_cycle_cny: f64,
    pub inferred_full_week_usd: Option<f64>,
    pub inferred_full_week_cny: Option<f64>,
    pub baseline_4w_usd: Option<f64>,
    pub baseline_4w_cny: Option<f64>,
    #[serde(default)]
    pub baseline_sample_count: usize,
    pub delta_vs_baseline_pct: Option<f64>,
    pub cache_hit_delta_pct: Option<f64>,
    pub status: AntiNerfStatus,
    pub coverage_percent: f64,
    pub note: String,
    pub history_weeks: Vec<WeeklyCyclePoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThrottleStatus {
    Normal,
    Slow,
    Throttled,
    NoData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TpsSamplePoint {
    pub timestamp_ms: i64,
    pub model: String,
    pub service_tier: ServiceTier,
    pub tps: f64,
    pub output_tokens: u64,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntiThrottleView {
    pub primary_model: String,
    pub service_tier: ServiceTier,
    pub last_tps: Option<f64>,
    pub last_tps_at_ms: Option<i64>,
    pub last_tps_is_stale: bool,
    pub cycle_mean_tps: Option<f64>,
    pub baseline_7d_tps: Option<f64>,
    pub baseline_7d_p50_tps: Option<f64>,
    pub baseline_7d_p90_tps: Option<f64>,
    pub delta_vs_baseline_pct: Option<f64>,
    pub timed_samples: u64,
    pub total_requests: u64,
    pub status: ThrottleStatus,
    pub recent_sparkline: Vec<TpsSamplePoint>,
    pub history_7d_samples: Vec<TpsSamplePoint>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenEquivalentCostsView {
    pub input_usd: f64,
    pub uncached_input_usd: f64,
    pub cached_input_usd: f64,
    pub cache_write_input_usd: f64,
    pub output_usd: f64,
    pub reasoning_output_usd: f64,
    pub long_context_premium_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAggregateView {
    pub requests: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_rate_pct: f64,
    pub total_cost_usd: f64,
    pub total_cost_cny: f64,
    pub cache_savings_usd: f64,
    pub cache_savings_cny: f64,
    pub token_costs: TokenEquivalentCostsView,
    pub priced_tokens: u64,
    pub unpriced_tokens: u64,
    pub coverage_percent: f64,
    pub estimated_requests: u64,
    pub long_context_requests: u64,
    pub timed_requests: u64,
    pub avg_tps: Option<f64>,
    pub last_tps: Option<f64>,
    pub last_tps_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricePeriodSummaryView {
    pub version: String,
    pub service_tier: ServiceTier,
    pub effective_from_ms: Option<i64>,
    pub effective_to_ms: Option<i64>,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
    pub requests: u64,
    pub equivalent_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelBreakdownView {
    pub model_id: String,
    pub normalized_model: Option<String>,
    pub display_name: String,
    pub vendor: String,
    pub service_tier: ServiceTier,
    pub pricing_source: String, // "built-in" | "fetched" | "override-file" | "override" | "estimated" | "unpriced"
    pub cost_share_pct: f64,
    pub stats: UsageAggregateView,
    pub price_periods: Vec<PricePeriodSummaryView>,
    pub recent_sparkline: Vec<TpsSamplePoint>,
    pub baseline_7d_tps: Option<f64>,
    pub throttle_status: ThrottleStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBundleView {
    pub five_hour: UsageAggregateView,
    pub five_hour_start_ms: i64,
    pub five_hour_is_quota_aligned: bool,
    pub today: UsageAggregateView,
    pub this_week: UsageAggregateView,
    pub this_week_start_ms: i64,
    pub this_week_end_ms: i64,
    pub this_week_is_quota_aligned: bool,
    pub rolling_7d: UsageAggregateView,
    pub all_time: UsageAggregateView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyPointView {
    pub date: String, // YYYY-MM-DD
    pub cost_usd: f64,
    pub cost_cny: f64,
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub requests: u64,
    pub cache_hit_rate_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyPointView {
    pub iso_year: i32,
    pub iso_week: u32,
    pub week_start: String,
    pub week_end: String,
    pub active_days: usize,
    pub wow_cost_delta_pct: Option<f64>,
    pub cost_usd: f64,
    pub cost_cny: f64,
    pub total_tokens: u64,
    pub requests: u64,
    pub cache_hit_rate_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummaryView {
    pub session_id: String,
    pub provider: ProviderId,
    pub source: String,
    pub title: Option<String>,
    pub primary_model: String,
    pub first_at_ms: i64,
    pub last_at_ms: i64,
    pub requests: u64,
    pub total_tokens: u64,
    pub cache_hit_rate_pct: f64,
    pub cost_usd: f64,
    pub cost_cny: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRequestsQuery {
    pub provider: ProviderId,
    pub session_id: String,
    pub before: Option<SessionRequestCursor>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct SessionRequestCursor {
    pub timestamp_ms: i64,
    pub id: String,
}

impl TryFrom<String> for SessionRequestCursor {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let (timestamp, id) = value
            .split_once(':')
            .filter(|(_, id)| !id.is_empty())
            .ok_or("请求明细分页游标无效")?;
        Ok(Self {
            timestamp_ms: timestamp.parse().map_err(|_| "请求明细分页游标无效")?,
            id: id.to_string(),
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRequestsPage {
    pub items: Vec<SessionRequestView>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRequestView {
    pub id: String,
    pub timestamp_ms: i64,
    pub model: String,
    pub service_tier: ServiceTier,
    pub total_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_hit_rate_pct: f64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub duration_ms: Option<f64>,
    pub output_duration_ms: Option<f64>,
    pub tps: Option<f64>,
}

impl From<UsageEvent> for SessionRequestView {
    fn from(event: UsageEvent) -> Self {
        let total_input_tokens = event.total_input_tokens();
        let tps = event
            .primary_tps_sample()
            .map(|(tokens, seconds)| tokens as f64 / seconds)
            .filter(|sample| sample.is_finite());
        let valid_duration = |ms: &f64| ms.is_finite() && *ms > 0.0;
        Self {
            id: event.id,
            timestamp_ms: event.timestamp_ms,
            model: event.model,
            service_tier: event.service_tier,
            total_input_tokens,
            uncached_input_tokens: event.uncached_input_tokens,
            cache_read_tokens: event.cache_read_tokens,
            cache_write_tokens: event.cache_write_tokens,
            cache_hit_rate_pct: cache_hit_rate_pct(
                event.uncached_input_tokens,
                event.cache_read_tokens,
            ),
            output_tokens: event.output_tokens,
            reasoning_tokens: event.reasoning_tokens,
            duration_ms: event.duration_ms.filter(valid_duration),
            output_duration_ms: event.output_duration_ms.filter(valid_duration),
            tps,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSummaryView {
    pub source: String,
    pub sessions: usize,
    pub requests: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub cost_cny: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgyStatuslineState {
    Missing,
    Configured,
    Disabled,
    OtherHook,
    Unreadable,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiagnostics {
    pub files_scanned: usize,
    pub parse_errors: usize,
    pub oversized_lines: usize,
    pub invalid_records: usize,
    pub statusline_configured: Option<bool>,
    #[serde(default)]
    pub statusline_state: Option<AgyStatuslineState>,
    #[serde(default)]
    pub statusline_snapshot_at_ms: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub provider: ProviderId,
    pub display_name: String,
    pub enabled: bool,
    pub plan_tier: Option<String>,
    pub subscription_monthly_usd: f64,
    pub freshness: FreshnessState,
    pub snapshot_age_secs: Option<i64>,
    /// Distinguishes a weekly-only plan from a missing 5h reading.
    #[serde(default)]
    pub weekly_quota_only: bool,
    pub five_hour_quota: Option<QuotaCardView>,
    pub weekly_quota: Option<QuotaCardView>,
    pub secondary_buckets: Vec<QuotaCardView>,
    pub capacity: CapacityEstimateView,
    pub anti_nerf: AntiNerfView,
    pub anti_throttle: AntiThrottleView,
    #[serde(default)]
    pub tps_by_model_tier: Vec<AntiThrottleView>,
    pub windows: WindowBundleView,
    pub models_this_week: Vec<ModelBreakdownView>,
    pub models_5h: Vec<ModelBreakdownView>,
    pub models_today: Vec<ModelBreakdownView>,
    pub models_rolling_7d: Vec<ModelBreakdownView>,
    pub daily: Vec<DailyPointView>,
    pub weekly: Vec<WeeklyPointView>,
    pub sessions: Vec<SessionSummaryView>,
    #[serde(default)]
    pub sessions_by_tokens: Vec<SessionSummaryView>,
    #[serde(default)]
    pub sessions_by_time: Vec<SessionSummaryView>,
    pub sources: Vec<SourceSummaryView>,
    pub diagnostics: ProviderDiagnostics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CombinedSummaryView {
    pub weekly_cost_usd: f64,
    pub weekly_cost_cny: f64,
    pub today_cost_usd: f64,
    pub today_cost_cny: f64,
    pub monthly_projected_usd: f64,
    pub monthly_projected_cny: f64,
    pub combined_subscription_monthly_usd: f64,
    pub roi_multiplier: Option<f64>,
    pub total_cache_savings_usd: f64,
    pub total_cache_savings_cny: f64,
    pub overall_cache_hit_rate_pct: f64,
    pub combined_daily: Vec<CombinedDailyPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CombinedDailyPoint {
    pub date: String,
    pub antigravity_usd: f64,
    pub codex_usd: f64,
    pub total_usd: f64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardViewModel {
    pub revision: u64,
    pub generated_at_ms: i64,
    #[serde(default)]
    pub local_date: String,
    #[serde(default)]
    pub usage_history_from: String,
    pub currency: CurrencyMode,
    pub usd_to_cny: f64,
    pub combined: CombinedSummaryView,
    pub providers: Vec<ProviderView>,
    pub catalog_date: String,
    #[serde(default)]
    pub pricing_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PillHealthTone {
    Good,
    Warning,
    Danger,
    Stale,
    Empty,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PillProviderBadge {
    pub provider: ProviderId,
    pub short_label: String,
    pub remaining_percent: Option<f64>,
    pub window_label: String,
    pub reset_in_secs: Option<i64>,
    pub reset_at_ms: Option<i64>,
    #[serde(default)]
    pub freshness: FreshnessState,
    pub last_tps: Option<f64>,
    pub last_tps_at_ms: Option<i64>,
    pub throttle_status: ThrottleStatus,
    pub tone: PillHealthTone,
    pub is_alerting: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PillSnapshot {
    pub revision: u64,
    pub generated_at_ms: i64,
    pub currency: CurrencyMode,
    pub weekly_total_usd: f64,
    pub weekly_total_cny: f64,
    pub providers: Vec<PillProviderBadge>,
    pub tooltip_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AlertKind {
    LowQuota,
    EarlyExhaustion,
    SuspectedThrottle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertEvent {
    pub dedup_key: String,
    pub provider: ProviderId,
    pub kind: AlertKind,
    pub title: String,
    pub body: String,
    pub created_at_ms: i64,
}

// ============================================================================
// Pricing Editor & Official Diff Preview Types
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectivePricingRow {
    pub model_id: String,
    pub display_name: String,
    pub vendor: String,
    pub source: String, // "built-in" | "fetched" | "override-file" | "override"
    pub match_mode: String,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
    pub long_context_threshold: Option<u64>,
    pub fast_multiplier: Option<f64>,
    pub flex_multiplier: Option<f64>,
    pub period_count: usize,
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfficialSourceStatus {
    pub vendor: String,
    pub url: String,
    pub ok: bool,
    pub parsed_models: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingRateTuple {
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingDiffEntry {
    pub model_id: String,
    pub display_name: String,
    pub vendor: String,
    pub status: String, // "changed" | "added" | "unchanged"
    pub current: Option<PricingRateTuple>,
    pub fetched: PricingRateTuple,
    pub source_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingDiffReport {
    pub checked_at_ms: i64,
    pub sources: Vec<OfficialSourceStatus>,
    pub entries: Vec<PricingDiffEntry>,
    pub proposed_toml: Option<String>,
    #[serde(default)]
    pub file_version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebServerStatus {
    pub running: bool,
    pub port: u16,
    pub url: Option<String>,
}
