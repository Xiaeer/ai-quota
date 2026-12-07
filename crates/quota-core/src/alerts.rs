use std::collections::HashMap;

use crate::config::AlertConfig;
use crate::forecast::{FIVE_HOUR_MS, WEEKLY_MS};
use crate::ledger::DEFAULT_SCOPE_KEY;
use crate::model::{
    AlertEvent, AlertKind, DashboardViewModel, ForecastStatus, FreshnessState, ProviderId,
    QuotaCardView, ThrottleStatus, WindowKind,
};

const THROTTLE_COOLDOWN_MS: i64 = 30 * 60_000;
pub(crate) const ALERT_RETENTION_MS: i64 = 2 * WEEKLY_MS;

#[derive(Default)]
pub struct AlertEngine {
    fired: HashMap<String, i64>,
}

impl AlertEngine {
    pub(crate) fn with_deliveries(fired: HashMap<String, i64>) -> Self {
        Self { fired }
    }

    pub(crate) fn release(&mut self, alert: &AlertEvent) {
        if self.fired.get(&alert.dedup_key) == Some(&alert.created_at_ms) {
            self.fired.remove(&alert.dedup_key);
        }
    }

    fn reserve(&mut self, key: &str, now_ms: i64, cooldown: Option<i64>) -> bool {
        if let Some(&last) = self.fired.get(key) {
            if cooldown.is_none_or(|ms| now_ms.saturating_sub(last) < ms) {
                return false;
            }
        }
        self.fired.insert(key.to_owned(), now_ms);
        true
    }

    pub fn evaluate(&mut self, vm: &DashboardViewModel, cfg: &AlertConfig) -> Vec<AlertEvent> {
        self.evaluate_scoped(vm, cfg, &HashMap::new())
    }

    pub(crate) fn evaluate_scoped(
        &mut self,
        vm: &DashboardViewModel,
        cfg: &AlertConfig,
        scopes: &HashMap<ProviderId, String>,
    ) -> Vec<AlertEvent> {
        if !cfg.enabled {
            return Vec::new();
        }
        let now_ms = vm.generated_at_ms;
        self.fired
            .retain(|_, ts| now_ms.saturating_sub(*ts) < ALERT_RETENTION_MS);
        let mut out = Vec::new();

        for p in vm.providers.iter().filter(|p| p.enabled) {
            let scope = scopes
                .get(&p.provider)
                .map_or(DEFAULT_SCOPE_KEY, String::as_str);
            let prefix = format!("{}:{scope}", p.provider.as_str());
            for card in p.five_hour_quota.iter().chain(p.weekly_quota.iter()) {
                if card.freshness != FreshnessState::Live || card.is_estimated || card.disabled {
                    continue;
                }
                let (cycle, cooldown) = alert_cycle(card);
                let bucket = format!(
                    "{prefix}:{}:{}:{cycle}",
                    card.window_kind.as_str(),
                    card.bucket_id
                );
                if let Some(rem) = card
                    .remaining_percent
                    .filter(|r| *r <= cfg.low_quota_threshold_pct)
                {
                    let key = format!("low:{bucket}");
                    if self.reserve(&key, now_ms, cooldown) {
                        out.push(AlertEvent {
                            dedup_key: key,
                            provider: p.provider,
                            kind: AlertKind::LowQuota,
                            title: format!("{} {}偏低", p.display_name, card.label),
                            body: format!("当前剩余 {rem:.1}%，请注意规划使用节奏。"),
                            created_at_ms: now_ms,
                        });
                    }
                }
                if cfg.notify_early_exhaustion && card.forecast.status == ForecastStatus::Estimated
                {
                    let key = format!("exhaust:{bucket}");
                    if self.reserve(&key, now_ms, cooldown) {
                        out.push(AlertEvent {
                            dedup_key: key,
                            provider: p.provider,
                            kind: AlertKind::EarlyExhaustion,
                            title: format!("{} {}耗尽预警", p.display_name, card.label),
                            body: card.forecast.summary_text.clone(),
                            created_at_ms: now_ms,
                        });
                    }
                }
            }

            let throttle = &p.anti_throttle;
            if cfg.notify_throttle
                && throttle.status == ThrottleStatus::Throttled
                && !throttle.last_tps_is_stale
            {
                let key = format!(
                    "throttle:{prefix}:{}:{}",
                    throttle.primary_model,
                    throttle.service_tier.as_str()
                );
                if self.reserve(&key, now_ms, Some(THROTTLE_COOLDOWN_MS)) {
                    let last = throttle.last_tps.unwrap_or(0.0);
                    let base = throttle.baseline_7d_tps.unwrap_or(0.0);
                    out.push(AlertEvent {
                        dedup_key: key,
                        provider: p.provider,
                        kind: AlertKind::SuspectedThrottle,
                        title: format!("{} 疑似限速", p.display_name),
                        body: format!(
                            "{} 近期输出速度降至 {:.1} t/s（7日均值 {:.1} t/s）。",
                            throttle.primary_model, last, base
                        ),
                        created_at_ms: now_ms,
                    });
                }
            }
        }
        out
    }
}

fn alert_cycle(card: &QuotaCardView) -> (String, Option<i64>) {
    if card.window_mode != "rolling" {
        if let Some(reset) = card.reset_at_ms.filter(|ms| *ms > 86_400_000) {
            return (reset.to_string(), None);
        }
    }
    let cooldown = match card.window_kind {
        WindowKind::Weekly => WEEKLY_MS,
        WindowKind::FiveHour | WindowKind::Other => FIVE_HOUR_MS,
    };
    ("cooldown".to_owned(), Some(cooldown))
}
