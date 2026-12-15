use chrono::{DateTime, Local, TimeZone, Utc};

use crate::model::{
    AntiNerfStatus, AntiNerfView, AntiThrottleView, CapacityConfidence, CapacityEstimateView,
    ForecastEstimateSnapshot, ForecastStatus, ForecastView, ProviderId, QuotaBucketKind,
    QuotaSnapshot, QuotaSourceKind, ServiceTier, ThrottleStatus, TpsSamplePoint, UsageEvent,
    WeeklyCyclePoint, WeeklyCycleRecord, WindowKind,
};

pub const FIVE_HOUR_MS: i64 = 5 * 3_600_000;
pub const WEEKLY_MS: i64 = 7 * 86_400_000;
pub const SNAPSHOT_FRESHNESS_MS: i64 = 5 * 60_000;
pub const MAX_TREND_WINDOW_MS: i64 = 60 * 60_000;
const RESET_TOLERANCE_MS: i64 = 60_000;
pub(crate) const ROLLING_RESET_TOLERANCE_MS: i64 = 5 * 60_000;
const FIXED_RESET_GROUP_TOLERANCE_MS: i64 = 5 * 60_000;
const FIXED_WINDOW_EVIDENCE_MIN_SPAN_MS: i64 = 2 * FIXED_RESET_GROUP_TOLERANCE_MS;
const FALLBACK_RESET_PERCENT_DROP: f64 = 20.0;
const FRESH_WINDOW_MAX_USED_PERCENT: f64 = 5.0;
const MIN_SAMPLES: usize = 3;
const MIN_OBSERVATION_MS: i64 = 5 * 60_000;

/// Aligns a fixed quota reset boundary to the active period containing `now_ms`.
pub fn align_quota_cycle(reset_at_ms: i64, period_ms: i64, now_ms: i64) -> (i64, i64) {
    let p = period_ms.max(1);
    let mut end = reset_at_ms;
    if end <= now_ms {
        let behind = now_ms - end;
        let steps = (behind / p) + 1;
        end += steps * p;
    }
    (end - p, end)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowModeHint {
    Fixed,
    Rolling,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct WeeklyWindowContext {
    pub is_rolling: bool,
    pub epoch_start_ms: i64,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
}

fn normalized_opt_plan(snap: &QuotaSnapshot) -> Option<String> {
    let norm = crate::ledger::normalize_plan_tier(snap.plan_tier.as_deref());
    if norm.is_empty() {
        None
    } else {
        Some(norm)
    }
}

pub(crate) fn split_configuration_segments<'a>(
    snapshots: &[&'a QuotaSnapshot],
) -> Vec<Vec<&'a QuotaSnapshot>> {
    let mut ordered = snapshots.to_vec();
    ordered.sort_by_key(|s| s.observed_at_ms);
    let mut segments: Vec<Vec<&'a QuotaSnapshot>> = Vec::new();
    let mut current: Vec<&'a QuotaSnapshot> = Vec::new();
    // Remember the last known plan tier and window duration within `current` so an intervening
    // snapshot with missing `plan_tier` or `window_duration_mins` NEVER glues two distinct plans
    // or window configurations into the same segment.
    let mut seg_plan: Option<String> = None;
    let mut seg_dur: Option<i64> = None;

    for snap in ordered {
        let snap_plan = normalized_opt_plan(snap);
        let snap_dur = snap.window_duration_mins;
        let plan_changed = seg_plan
            .as_deref()
            .zip(snap_plan.as_deref())
            .is_some_and(|(a, b)| a != b);
        let dur_changed = seg_dur.zip(snap_dur).is_some_and(|(a, b)| a != b);

        if (plan_changed || dur_changed) && !current.is_empty() {
            segments.push(current);
            current = Vec::new();
            seg_plan = None;
            seg_dur = None;
        }
        current.push(snap);
        if snap_plan.is_some() {
            seg_plan = snap_plan;
        }
        if snap_dur.is_some() {
            seg_dur = snap_dur;
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

/// Resolves an unlabeled weekly archive using evidence from its own cycle and final quota epoch.
/// If the cycle contains conflicting plan evidence, keep the archive unlabeled.
pub fn current_weekly_epoch_plan_tier(
    snapshots: &[&QuotaSnapshot],
    cycle_start_ms: i64,
    cycle_end_ms: i64,
    is_rolling: bool,
) -> Option<String> {
    let in_cycle: Vec<_> = snapshots
        .iter()
        .copied()
        .filter(|s| {
            s.window_kind == WindowKind::Weekly
                && (cycle_start_ms..cycle_end_ms).contains(&s.observed_at_ms)
        })
        .collect();
    let belongs_to_cycle = |s: &QuotaSnapshot| {
        if is_rolling {
            s.reset_at_ms
                .is_none_or(|r| r > cycle_start_ms.saturating_add(FIXED_RESET_GROUP_TOLERANCE_MS))
        } else {
            s.reset_at_ms
                .is_some_and(|r| r.abs_diff(cycle_end_ms) <= FIXED_RESET_GROUP_TOLERANCE_MS as u64)
        }
    };
    let mut plans = in_cycle
        .iter()
        .filter(|s| belongs_to_cycle(s))
        .filter_map(|s| normalized_opt_plan(s));
    let plan = plans.next()?;
    if plans.any(|candidate| candidate != plan) {
        return None;
    }

    let segments = split_configuration_segments(&in_cycle);
    let current_segment = segments.last()?;
    let mode = window_mode_hint(current_segment);
    let epochs = split_quota_epochs(current_segment, mode);
    epochs
        .last()?
        .iter()
        .any(|s| belongs_to_cycle(s) && normalized_opt_plan(s).as_deref() == Some(plan.as_str()))
        .then_some(plan)
}

pub(crate) fn has_fixed_window_evidence(series: &[&QuotaSnapshot]) -> bool {
    let mut anchor: Option<(i64, i64)> = None;
    for s in series {
        let Some(r) = s.reset_at_ms else { continue };
        if let Some((a_obs, a_res)) = anchor {
            if (r - a_res).abs() <= FIXED_RESET_GROUP_TOLERANCE_MS {
                if (s.observed_at_ms - a_obs).abs() >= FIXED_WINDOW_EVIDENCE_MIN_SPAN_MS {
                    return true;
                }
                continue;
            }
        }
        anchor = Some((s.observed_at_ms, r));
    }
    false
}

fn reset_shift_tracks_rolling(prev: &QuotaSnapshot, cur: &QuotaSnapshot) -> bool {
    let (Some(pr), Some(cr)) = (prev.reset_at_ms, cur.reset_at_ms) else {
        return false;
    };
    (pr - prev.observed_at_ms - WEEKLY_MS).abs() <= ROLLING_RESET_TOLERANCE_MS
        && (cr - cur.observed_at_ms - WEEKLY_MS).abs() <= ROLLING_RESET_TOLERANCE_MS
        && ((cr - pr) - (cur.observed_at_ms - prev.observed_at_ms)).abs()
            <= ROLLING_RESET_TOLERANCE_MS
}

fn usage_looks_fresh_after_reset(high_water: Option<f64>, current: Option<f64>) -> bool {
    let (Some(hw), Some(cur)) = (high_water, current) else {
        return false;
    };
    if cur >= hw {
        return false;
    }
    (hw - cur) >= FALLBACK_RESET_PERCENT_DROP || cur <= FRESH_WINDOW_MAX_USED_PERCENT
}

pub(crate) fn is_rolling_epoch(series: &[&QuotaSnapshot], epoch_start_ms: i64) -> bool {
    let current_epoch: Vec<&&QuotaSnapshot> = series
        .iter()
        .filter(|s| s.observed_at_ms >= epoch_start_ms)
        .collect();
    if current_epoch.len() < 2 {
        return false;
    }
    let mut distinct_resets = std::collections::HashSet::new();
    let mut near_full = 0usize;
    for s in &current_epoch {
        let Some(r) = s.reset_at_ms else { continue };
        distinct_resets.insert(r / 1_000);
        if (r - s.observed_at_ms - WEEKLY_MS).abs() <= ROLLING_RESET_TOLERANCE_MS {
            near_full += 1;
        }
    }
    distinct_resets.len() >= 2 && (near_full as f64 / current_epoch.len() as f64) >= 0.75
}

pub(crate) fn window_mode_hint(segment: &[&QuotaSnapshot]) -> WindowModeHint {
    if has_fixed_window_evidence(segment) {
        return WindowModeHint::Fixed;
    }
    if let Some(first) = segment.first() {
        if is_rolling_epoch(segment, first.observed_at_ms) {
            return WindowModeHint::Rolling;
        }
    }
    WindowModeHint::Unknown
}

pub(crate) fn split_quota_epochs<'a>(
    segment: &[&'a QuotaSnapshot],
    mode: WindowModeHint,
) -> Vec<Vec<&'a QuotaSnapshot>> {
    let mut epochs: Vec<Vec<&'a QuotaSnapshot>> = Vec::new();
    let mut current: Vec<&'a QuotaSnapshot> = Vec::new();
    let mut prev: Option<&QuotaSnapshot> = None;
    let mut high_water: Option<f64> = None;

    for &snap in segment {
        let cur_pct = snap.used_percent;
        let looks_fresh = usage_looks_fresh_after_reset(high_water, cur_pct);
        let prev_reset = prev.and_then(|p| p.reset_at_ms);
        let cur_reset = snap.reset_at_ms;
        let comparable = prev_reset.is_some() && cur_reset.is_some();
        let reset_changed = comparable
            && (cur_reset.unwrap() - prev_reset.unwrap()).abs() > FIXED_RESET_GROUP_TOLERANCE_MS;
        let tracks_rolling =
            reset_changed && prev.is_some_and(|p| reset_shift_tracks_rolling(p, snap));

        let reset_boundary = reset_changed
            && (mode == WindowModeHint::Fixed
                || (mode == WindowModeHint::Unknown && (!tracks_rolling || looks_fresh))
                || (mode == WindowModeHint::Rolling && !tracks_rolling && looks_fresh));
        let percent_fallback = mode != WindowModeHint::Rolling && !comparable && looks_fresh;

        if !current.is_empty() && (reset_boundary || percent_fallback) {
            epochs.push(current);
            current = Vec::new();
            high_water = None;
        }
        current.push(snap);
        if let Some(p) = cur_pct {
            high_water = Some(high_water.map_or(p, |hw| hw.max(p)));
        }
        prev = Some(snap);
    }
    if !current.is_empty() {
        epochs.push(current);
    }
    epochs
}

/// Evaluates whether the CURRENT plan segment + quota epoch is fixed or rolling,
/// ensuring an older plan's fixed-window history never overrides a new plan's rolling window!
pub fn resolve_weekly_window_context(
    series: &[&QuotaSnapshot],
    latest: &QuotaSnapshot,
    now_ms: i64,
) -> Option<WeeklyWindowContext> {
    resolve_weekly_window_context_with_hint(series, latest, now_ms, false)
}

/// Same as `resolve_weekly_window_context`, plus accepts `prior_rolling_hint` derived from
/// permanent `weekly_cycle_archive.window_mode == "rolling"` so that when 14-day snapshot
/// retention prunes sparse rolling snapshots down to 1 remaining snapshot, it stays `rolling`
/// instead of flipping to `fixed` and spawning duplicate archive rows.
pub fn resolve_weekly_window_context_with_hint(
    series: &[&QuotaSnapshot],
    latest: &QuotaSnapshot,
    now_ms: i64,
    prior_rolling_hint: bool,
) -> Option<WeeklyWindowContext> {
    let reset_ms = latest.reset_at_ms.filter(|r| *r > 86_400_000)?;
    let segments = split_configuration_segments(series);
    let current_segment = segments.last()?;
    let mode = window_mode_hint(current_segment);
    let epochs = split_quota_epochs(current_segment, mode);
    let current_epoch = epochs.last()?;
    let epoch_start_ms = current_epoch
        .first()
        .map(|s| s.observed_at_ms)
        .unwrap_or(latest.observed_at_ms);

    let single_snap_rolling = prior_rolling_hint
        && segments.len() == 1
        && epochs.len() == 1
        && current_epoch.len() == 1
        && (reset_ms - latest.observed_at_ms - WEEKLY_MS).abs() <= ROLLING_RESET_TOLERANCE_MS;
    let is_rolling = !has_fixed_window_evidence(current_segment)
        && (is_rolling_epoch(current_segment, epoch_start_ms) || single_snap_rolling);

    if is_rolling {
        let has_prior_boundary = segments.len() > 1 || epochs.len() > 1;
        let rolling_start = if has_prior_boundary {
            epoch_start_ms.max(now_ms - WEEKLY_MS)
        } else {
            now_ms - WEEKLY_MS
        };
        let anchor_ms = latest.observed_at_ms;
        let step = ((anchor_ms - epoch_start_ms).max(0)) / WEEKLY_MS;
        let archive_start = epoch_start_ms + step * WEEKLY_MS;
        Some(WeeklyWindowContext {
            is_rolling: true,
            epoch_start_ms: archive_start,
            window_start_ms: rolling_start,
            window_end_ms: reset_ms,
        })
    } else {
        let (s, e) = align_quota_cycle(reset_ms, WEEKLY_MS, now_ms);
        Some(WeeklyWindowContext {
            is_rolling: false,
            epoch_start_ms: s,
            window_start_ms: s,
            window_end_ms: e,
        })
    }
}

pub fn is_rolling_weekly_series(snapshots: &[&QuotaSnapshot]) -> bool {
    let segments = split_configuration_segments(snapshots);
    let Some(current_segment) = segments.last() else {
        return false;
    };
    if has_fixed_window_evidence(current_segment) {
        return false;
    }
    let mode = window_mode_hint(current_segment);
    let epochs = split_quota_epochs(current_segment, mode);
    let Some(current_epoch) = epochs.last() else {
        return false;
    };
    let epoch_start = current_epoch.first().map(|s| s.observed_at_ms).unwrap_or(0);
    is_rolling_epoch(current_segment, epoch_start)
}

pub fn select_latest_account_snapshot(
    snapshots: &[QuotaSnapshot],
    window_kind: WindowKind,
    now_ms: i64,
) -> Option<&QuotaSnapshot> {
    let mut primary_structured: Option<&QuotaSnapshot> = None;
    let mut other_account: Option<&QuotaSnapshot> = None;

    for s in snapshots {
        if s.window_kind != window_kind || s.observed_at_ms > now_ms {
            continue;
        }
        if s.bucket_kind != QuotaBucketKind::Account {
            continue;
        }
        if s.is_account_primary && s.source_kind == QuotaSourceKind::StructuredLog {
            if primary_structured.is_none_or(|p| s.observed_at_ms >= p.observed_at_ms) {
                primary_structured = Some(s);
            }
        } else if other_account.is_none_or(|p| s.observed_at_ms >= p.observed_at_ms) {
            other_account = Some(s);
        }
    }

    let Some(primary) = primary_structured else {
        return other_account;
    };
    if let Some(alt) = other_account {
        let alt_valid = alt.used_percent.is_some() && alt.reset_at_ms.is_some_and(|r| r > now_ms);
        if alt.observed_at_ms > primary.observed_at_ms && alt_valid {
            let primary_expired = primary.reset_at_ms.is_some_and(|r| r <= now_ms);
            let plan_changed = normalized_opt_plan(primary)
                .zip(normalized_opt_plan(alt))
                .is_some_and(|(a, b)| a != b);
            let primary_stale = alt.observed_at_ms - primary.observed_at_ms > SNAPSHOT_FRESHNESS_MS;
            let same_reset = primary
                .reset_at_ms
                .zip(alt.reset_at_ms)
                .is_some_and(|(a, b)| (a - b).abs() <= RESET_TOLERANCE_MS);
            if same_reset || primary_expired || plan_changed || primary_stale {
                return Some(alt);
            }
        }
    }
    Some(primary)
}

fn resets_belong_to_same_window(
    cand: &QuotaSnapshot,
    anchor: &QuotaSnapshot,
    is_rolling: bool,
) -> bool {
    let (Some(cr), Some(ar)) = (cand.reset_at_ms, anchor.reset_at_ms) else {
        return false;
    };
    if !is_rolling {
        return (cr - ar).abs() <= RESET_TOLERANCE_MS;
    }
    let dt = anchor.observed_at_ms - cand.observed_at_ms;
    let dr = ar - cr;
    (dr - dt).abs() <= ROLLING_RESET_TOLERANCE_MS
}

/// Computes burn-rate quota depletion forecast for any provider/window using historical snapshots.
/// Supports both fixed and rolling weekly windows, and strictly invalidates `last_estimate` on usage drops.
pub fn compute_quota_forecast(
    latest: &QuotaSnapshot,
    all_snapshots: &[QuotaSnapshot],
    now_ms: i64,
) -> ForecastView {
    let empty = |status: ForecastStatus, summary: &str| ForecastView {
        status,
        percentage_points_per_hour: None,
        estimated_exhausted_at_ms: None,
        sample_count: 0,
        observed_duration_ms: 0,
        percentage_point_change: None,
        lookback_ms: 15 * 60_000,
        insufficient_reason: None,
        last_estimate: None,
        summary_text: summary.to_string(),
    };

    let (Some(used_pct), Some(reset_ms)) = (latest.used_percent, latest.reset_at_ms) else {
        return empty(ForecastStatus::Unavailable, "暂无有效重置边界，无法预测");
    };
    if !used_pct.is_finite() || !(0.0..=100.0).contains(&used_pct) || reset_ms <= 86_400_000 {
        return empty(ForecastStatus::Unavailable, "额度未激活或边界缺失");
    }
    if reset_ms <= now_ms {
        return empty(ForecastStatus::Expired, "当前窗口已过重置时间，等待新快照");
    }
    if used_pct >= 100.0 {
        return if now_ms - latest.observed_at_ms > SNAPSHOT_FRESHNESS_MS {
            empty(ForecastStatus::Stale, "旧快照显示已耗尽，等待新数据")
        } else {
            empty(ForecastStatus::Exhausted, "当前窗口额度已耗尽，等待重置")
        };
    }

    let same_bucket_series: Vec<&QuotaSnapshot> = all_snapshots
        .iter()
        .filter(|s| {
            s.provider == latest.provider
                && s.bucket_id == latest.bucket_id
                && s.window_kind == latest.window_kind
                && s.source_kind == latest.source_kind
                && s.observed_at_ms <= latest.observed_at_ms
        })
        .collect();
    let is_rolling =
        latest.window_kind == WindowKind::Weekly && is_rolling_weekly_series(&same_bucket_series);

    let mut history: Vec<&QuotaSnapshot> = same_bucket_series
        .iter()
        .copied()
        .filter(|s| s.observed_at_ms >= latest.observed_at_ms - MAX_TREND_WINDOW_MS)
        .collect();
    history.sort_by_key(|b| std::cmp::Reverse(b.observed_at_ms));

    let mut series: Vec<(i64, f64)> = vec![(latest.observed_at_ms, used_pct)];
    let mut prev_used = used_pct;
    let mut prev_ts = latest.observed_at_ms;

    for cand in history {
        if cand.observed_at_ms == prev_ts {
            continue;
        }
        let Some(c_used) = cand.used_percent else {
            break;
        };
        if crate::ledger::normalize_plan_tier(cand.plan_tier.as_deref())
            != crate::ledger::normalize_plan_tier(latest.plan_tier.as_deref())
            || !resets_belong_to_same_window(cand, latest, is_rolling)
            || c_used > prev_used
        {
            break;
        }
        prev_used = c_used;
        prev_ts = cand.observed_at_ms;
        series.push((cand.observed_at_ms, c_used));
    }

    let min_change = if latest.window_kind == WindowKind::Weekly {
        1.0
    } else {
        2.0
    };
    let lookbacks: &[i64] = if latest.window_kind == WindowKind::Weekly {
        &[MAX_TREND_WINDOW_MS]
    } else {
        &[15 * 60_000, 30 * 60_000, MAX_TREND_WINDOW_MS]
    };

    let mut sample_count = series.len();
    let mut observed_duration_ms = 0i64;
    let mut pp_change = 0.0f64;
    let mut chosen_lookback = lookbacks[0];
    let mut insufficient_reason: Option<String> = Some("samples".to_string());

    for &lb in lookbacks {
        let count = series.partition_point(|(ts, _)| *ts >= latest.observed_at_ms - lb);
        let pts = &series[..count];
        let first = pts
            .last()
            .copied()
            .unwrap_or((latest.observed_at_ms, used_pct));
        let dur = latest.observed_at_ms - first.0;
        let change = used_pct - first.1;
        sample_count = pts.len();
        observed_duration_ms = dur;
        pp_change = change;
        chosen_lookback = lb;
        insufficient_reason = if sample_count < MIN_SAMPLES {
            Some("samples".to_string())
        } else if dur < MIN_OBSERVATION_MS {
            Some("duration".to_string())
        } else {
            None
        };
        if insufficient_reason.is_none() {
            break;
        }
    }

    let recover = || recover_last_estimate(latest, &same_bucket_series, is_rolling, now_ms);

    if now_ms - latest.observed_at_ms > SNAPSHOT_FRESHNESS_MS {
        let mut msg = "快照已超 5 分钟，暂不实时预测".to_string();
        let recovered = recover();
        if let Some(ref last) = recovered {
            msg = format!(
                "上次估计：预计 {} 耗尽（快照已旧）",
                fmt_local_clock(last.estimated_exhausted_at_ms)
            );
        }
        return ForecastView {
            status: ForecastStatus::Stale,
            percentage_points_per_hour: None,
            estimated_exhausted_at_ms: None,
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(pp_change),
            lookback_ms: chosen_lookback,
            insufficient_reason,
            last_estimate: recovered,
            summary_text: msg,
        };
    }

    if insufficient_reason.is_some() {
        return ForecastView {
            status: ForecastStatus::InsufficientData,
            percentage_points_per_hour: None,
            estimated_exhausted_at_ms: None,
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(pp_change),
            lookback_ms: chosen_lookback,
            insufficient_reason,
            last_estimate: recover(),
            summary_text: "样本积累中，待继续消耗后预测".to_string(),
        };
    }

    if pp_change <= 0.0 {
        return ForecastView {
            status: ForecastStatus::NoConsumption,
            percentage_points_per_hour: Some(0.0),
            estimated_exhausted_at_ms: None,
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(0.0),
            lookback_ms: chosen_lookback,
            insufficient_reason: None,
            last_estimate: recover(),
            summary_text: "近期无消耗，重置前不会耗尽".to_string(),
        };
    }

    if pp_change < min_change {
        return ForecastView {
            status: ForecastStatus::InsufficientData,
            percentage_points_per_hour: None,
            estimated_exhausted_at_ms: None,
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(pp_change),
            lookback_ms: chosen_lookback,
            insufficient_reason: Some("change".to_string()),
            last_estimate: recover(),
            summary_text: "近期波动过小，消耗平稳".to_string(),
        };
    }

    let pp_per_hour = pp_change / (observed_duration_ms as f64 / 3_600_000.0);
    let remaining_pp = (100.0 - used_pct).max(0.0);
    let exhaust_ms =
        latest.observed_at_ms + ((remaining_pp / pp_per_hour) * 3_600_000.0).round() as i64;

    if exhaust_ms <= now_ms {
        return ForecastView {
            status: ForecastStatus::Stale,
            percentage_points_per_hour: Some(pp_per_hour),
            estimated_exhausted_at_ms: None,
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(pp_change),
            lookback_ms: chosen_lookback,
            insufficient_reason: None,
            last_estimate: recover(),
            summary_text: "消耗速率过快，等待最新快照".to_string(),
        };
    }

    let estimate_snap = ForecastEstimateSnapshot {
        percentage_points_per_hour: pp_per_hour,
        estimated_exhausted_at_ms: exhaust_ms,
        observed_at_ms: latest.observed_at_ms,
        sample_count,
        observed_duration_ms,
    };

    if exhaust_ms < reset_ms {
        let earlier_secs = (reset_ms - exhaust_ms) / 1_000;
        let summary = format!(
            "按当前速率预计 {} 耗尽（早于重置 {}）",
            fmt_local_clock(exhaust_ms),
            crate::providers::antigravity::fmt_duration_short(earlier_secs)
        );
        ForecastView {
            status: ForecastStatus::Estimated,
            percentage_points_per_hour: Some(pp_per_hour),
            estimated_exhausted_at_ms: Some(exhaust_ms),
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(pp_change),
            lookback_ms: chosen_lookback,
            insufficient_reason: None,
            last_estimate: Some(estimate_snap),
            summary_text: summary,
        }
    } else {
        ForecastView {
            status: ForecastStatus::ResetsFirst,
            percentage_points_per_hour: Some(pp_per_hour),
            estimated_exhausted_at_ms: Some(exhaust_ms),
            sample_count,
            observed_duration_ms,
            percentage_point_change: Some(pp_change),
            lookback_ms: chosen_lookback,
            insufficient_reason: None,
            last_estimate: Some(estimate_snap),
            summary_text: format!("节奏健康（{pp_per_hour:.1}%/h），重置前不会耗尽"),
        }
    }
}

/// Replays historical observations strictly enforcing monotonic `used_percent` continuity:
/// any drop (e.g., 50% -> 10%) invalidates and clears prior `last_estimate`.
fn recover_last_estimate(
    latest: &QuotaSnapshot,
    same_bucket_series: &[&QuotaSnapshot],
    is_rolling: bool,
    now_ms: i64,
) -> Option<ForecastEstimateSnapshot> {
    let latest_used = latest.used_percent?;
    let plan = crate::ledger::normalize_plan_tier(latest.plan_tier.as_deref());
    let mut series: Vec<&QuotaSnapshot> = same_bucket_series
        .iter()
        .copied()
        .filter(|s| {
            crate::ledger::normalize_plan_tier(s.plan_tier.as_deref()) == plan
                && resets_belong_to_same_window(s, latest, is_rolling)
        })
        .collect();
    series.sort_by_key(|s| s.observed_at_ms);
    if series.len() < MIN_SAMPLES {
        return None;
    }

    let min_change = if latest.window_kind == WindowKind::Weekly {
        1.0
    } else {
        2.0
    };
    let mut best: Option<(ForecastEstimateSnapshot, f64)> = None;
    let mut prev_used: Option<f64> = None;
    let mut segment_start = 0usize;

    for i in 0..series.len() {
        let cur = series[i];
        let Some(cur_used) = cur.used_percent else {
            best = None;
            prev_used = None;
            segment_start = i + 1;
            continue;
        };
        if let Some(pu) = prev_used {
            if cur_used < pu {
                // Monotonicity broken: invalidate prior estimate & start fresh trend segment
                best = None;
                segment_start = i;
            }
        }
        prev_used = Some(cur_used);

        let cutoff = cur.observed_at_ms - MAX_TREND_WINDOW_MS;
        // The segment is sorted, contains no missing samples and never
        // crosses a decrease in usage. Each point leaves the window once.
        while segment_start < i && series[segment_start].observed_at_ms < cutoff {
            segment_start += 1;
        }
        let sample_count = i + 1 - segment_start;
        if sample_count < MIN_SAMPLES {
            continue;
        }
        let first = series[segment_start];
        let dur = cur.observed_at_ms - first.observed_at_ms;
        let change = cur_used - first.used_percent.unwrap_or(0.0);
        if dur >= MIN_OBSERVATION_MS && change >= min_change {
            let rate = change / (dur as f64 / 3_600_000.0);
            let ex =
                cur.observed_at_ms + (((100.0 - cur_used) / rate) * 3_600_000.0).round() as i64;
            if ex > now_ms {
                best = Some((
                    ForecastEstimateSnapshot {
                        percentage_points_per_hour: rate,
                        estimated_exhausted_at_ms: ex,
                        observed_at_ms: cur.observed_at_ms,
                        sample_count,
                        observed_duration_ms: dur,
                    },
                    cur_used,
                ));
            }
        }
    }

    best.and_then(|(est, est_used)| {
        if latest_used >= est_used {
            Some(est)
        } else {
            None
        }
    })
}

// ============================================================================
// Decision 2: Weekly Capacity Confidence (Snapshot-Aligned Inference)
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn compute_capacity_estimate(
    uncached_input_total: u64,
    cache_read_total: u64,
    cache_write_total: u64,
    input_at_snapshot: u64,
    weekly_used_percent: Option<f64>,
    weekly_expired: bool,
) -> CapacityEstimateView {
    let total_input = uncached_input_total
        .saturating_add(cache_read_total)
        .saturating_add(cache_write_total);
    let cache_denom = uncached_input_total.saturating_add(cache_read_total);
    let cache_hit_rate_pct = if cache_denom == 0 {
        0.0
    } else {
        (cache_read_total as f64 / cache_denom as f64) * 100.0
    };

    if weekly_expired {
        return CapacityEstimateView {
            used_input_tokens: total_input,
            uncached_input_tokens: uncached_input_total,
            cache_read_tokens: cache_read_total,
            cache_write_tokens: cache_write_total,
            cache_hit_rate_pct,
            inferred_full_week_input_tokens: None,
            inferred_remaining_input_tokens: None,
            confidence: CapacityConfidence::Unavailable,
            note: "周窗口已过重置时间，待新快照到达后重算容量".to_string(),
        };
    }

    // Divide ONLY snapshot-aligned input tokens (`<= observed_at_ms`) by snapshot `used_percent`
    // so post-snapshot spend never inflates inferred full-week capacity!
    match weekly_used_percent {
        Some(used) if used >= 3.0 && input_at_snapshot > 0 => {
            let full = ((input_at_snapshot as f64) * (100.0 / used)).round() as u64;
            let rem = full.saturating_sub(total_input);
            CapacityEstimateView {
                used_input_tokens: total_input,
                uncached_input_tokens: uncached_input_total,
                cache_read_tokens: cache_read_total,
                cache_write_tokens: cache_write_total,
                cache_hit_rate_pct,
                inferred_full_week_input_tokens: Some(full),
                inferred_remaining_input_tokens: Some(rem),
                confidence: CapacityConfidence::Reliable,
                note: format!("按快照时刻已用 {used:.1}% 与 {cache_hit_rate_pct:.1}% 缓存率推算"),
            }
        }
        Some(used) if used > 0.0 && input_at_snapshot > 0 => {
            let full = ((input_at_snapshot as f64) * (100.0 / used)).round() as u64;
            let rem = full.saturating_sub(total_input);
            CapacityEstimateView {
                used_input_tokens: total_input,
                uncached_input_tokens: uncached_input_total,
                cache_read_tokens: cache_read_total,
                cache_write_tokens: cache_write_total,
                cache_hit_rate_pct,
                inferred_full_week_input_tokens: Some(full),
                inferred_remaining_input_tokens: Some(rem),
                confidence: CapacityConfidence::LowSample,
                note: format!("当前周已用仅 {used:.1}%（<3%），估算波动较大"),
            }
        }
        _ => CapacityEstimateView {
            used_input_tokens: total_input,
            uncached_input_tokens: uncached_input_total,
            cache_read_tokens: cache_read_total,
            cache_write_tokens: cache_write_total,
            cache_hit_rate_pct,
            inferred_full_week_input_tokens: None,
            inferred_remaining_input_tokens: None,
            confidence: CapacityConfidence::Unavailable,
            note: "等待周额度消耗快照以反推满周可用 Token".to_string(),
        },
    }
}

// ============================================================================
// Decision 3: Anti-Nerf Radar (Snapshot-Aligned + Overlap-Free Baseline)
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn compute_anti_nerf(
    used_cycle_usd_total: f64,
    used_cycle_usd_at_snapshot: f64,
    weekly_used_percent: Option<f64>,
    weekly_expired: bool,
    current_cache_hit_rate_pct: f64,
    coverage_percent: f64,
    usd_to_cny: f64,
    current_cycle_start_ms: i64,
    current_cycle_end_ms: i64,
    current_plan_tier: Option<&str>,
    archived_cycles: &[WeeklyCycleRecord],
) -> AntiNerfView {
    let inferred_full_week_usd = match weekly_used_percent {
        Some(used) if !weekly_expired && used > 0.0 && used_cycle_usd_at_snapshot > 0.0 => {
            Some(used_cycle_usd_at_snapshot * (100.0 / used))
        }
        _ => None,
    };

    let current_plan_norm = crate::ledger::normalize_plan_tier(current_plan_tier);

    // Exclude the current cycle, any overlapping rolling/jittered archive interval, AND any
    // cycle from a different `plan_tier` so switching plans (e.g. Pro -> Plus) NEVER compares
    // across plans or falsely flags Tightening! Fixed cycles that fully finished before the
    // current cycle started (e.g. early/5-day resets) remain eligible even if their nominal
    // 7-day `cycle_end_ms` extended past `current_cycle_start_ms`.
    let prior_valid: Vec<&WeeklyCycleRecord> = archived_cycles
        .iter()
        .rev()
        .filter(|c| {
            let same_plan =
                crate::ledger::normalize_plan_tier(c.plan_tier.as_deref()) == current_plan_norm;
            let is_same_cycle = (c.cycle_start_ms - current_cycle_start_ms).abs() <= 5 * 60_000;
            let ended_before_current = c.window_mode == "fixed"
                && c.cycle_start_ms < current_cycle_start_ms - 5 * 60_000
                && c.updated_at_ms <= current_cycle_start_ms + 5 * 60_000;
            let overlaps_current =
                c.cycle_end_ms > current_cycle_start_ms && c.cycle_start_ms < current_cycle_end_ms;
            let too_close = (c.cycle_start_ms - current_cycle_start_ms).abs() < 5 * 86_400_000;
            same_plan
                && !is_same_cycle
                && (ended_before_current || (!overlaps_current && !too_close))
                && c.max_used_percent >= 10.0
                && c.inferred_full_week_usd.is_some_and(|v| v > 0.0)
        })
        .take(4)
        .collect();

    let baseline_4w_usd = if prior_valid.is_empty() {
        None
    } else {
        let sum: f64 = prior_valid
            .iter()
            .filter_map(|c| c.inferred_full_week_usd)
            .sum();
        Some(sum / prior_valid.len() as f64)
    };
    let baseline_cache_rate = if prior_valid.is_empty() {
        None
    } else {
        let sum: f64 = prior_valid.iter().map(|c| c.cache_hit_rate_pct).sum();
        Some(sum / prior_valid.len() as f64)
    };

    let cache_hit_delta_pct = baseline_cache_rate.map(|b| current_cache_hit_rate_pct - b);

    let (delta_vs_baseline_pct, status, note) =
        match (inferred_full_week_usd, baseline_4w_usd, weekly_used_percent) {
            (Some(full), Some(base), Some(used)) if used >= 10.0 && base > 1e-6 => {
                let delta = ((full - base) / base) * 100.0;
                let cache_hint = cache_hit_delta_pct
                    .map(|d| format!("（缓存率 {:+.1}%）", d))
                    .unwrap_or_default();
                if delta <= -15.0 {
                    (
                        Some(delta),
                        AntiNerfStatus::Tightening,
                        format!(
                            "较近{}周均值低 {:.1}%，疑似降额{}",
                            prior_valid.len(),
                            -delta,
                            cache_hint
                        ),
                    )
                } else if delta >= 15.0 {
                    (
                        Some(delta),
                        AntiNerfStatus::Generous,
                        format!(
                            "较近{}周均值高 {:.1}%{}",
                            prior_valid.len(),
                            delta,
                            cache_hint
                        ),
                    )
                } else {
                    (
                        Some(delta),
                        AntiNerfStatus::Normal,
                        format!(
                            "与近{}周均值持平（{:+.1}%）{}",
                            prior_valid.len(),
                            delta,
                            cache_hint
                        ),
                    )
                }
            }
            (Some(_), None, _) => (
                None,
                AntiNerfStatus::Insufficient,
                "首周建档中，下周起自动对比是否降额".to_string(),
            ),
            (Some(_), Some(_), Some(used)) => (
                None,
                AntiNerfStatus::Insufficient,
                format!("本周已用仅 {used:.1}%（需 ≥10% 后再判定是否降额）"),
            ),
            _ => (
                None,
                AntiNerfStatus::Insufficient,
                "暂无有效满周估值样本".to_string(),
            ),
        };

    // The ledger already scopes the archive to this provider, account and quota bucket.
    // Show plan changes in the timeline while keeping baseline comparisons plan-specific.
    let history_weeks: Vec<WeeklyCyclePoint> = archived_cycles
        .iter()
        .map(|c| {
            let is_current_plan =
                crate::ledger::normalize_plan_tier(c.plan_tier.as_deref()) == current_plan_norm;
            let is_current =
                !weekly_expired && is_current_plan && c.cycle_start_ms == current_cycle_start_ms;
            WeeklyCyclePoint {
                cycle_start_ms: c.cycle_start_ms,
                cycle_end_ms: c.cycle_end_ms,
                label: fmt_local_short_date(c.cycle_start_ms),
                max_used_percent: c.max_used_percent,
                used_input_tokens: c.used_input_tokens,
                used_total_tokens: c.used_total_tokens,
                requests: c.requests,
                used_uncached_input_tokens: c.used_uncached_input_tokens,
                used_cache_read_tokens: c.used_cache_read_tokens,
                used_cache_write_tokens: c.used_cache_write_tokens,
                used_output_tokens: c.used_output_tokens,
                used_reasoning_tokens: c.used_reasoning_tokens,
                cache_hit_rate_pct: c.cache_hit_rate_pct,
                used_cost_usd: c.used_cost_usd,
                inferred_full_week_usd: c.inferred_full_week_usd,
                inferred_full_week_input_tokens: c.inferred_full_week_input_tokens,
                inferred_full_week_total_tokens: c.inferred_full_week_total_tokens,
                models: c.models.clone(),
                is_current,
                is_current_plan,
                window_mode: c.window_mode.clone(),
                plan_tier: c.plan_tier.clone(),
            }
        })
        .collect();

    AntiNerfView {
        used_cycle_usd: used_cycle_usd_total,
        used_cycle_cny: used_cycle_usd_total * usd_to_cny,
        inferred_full_week_usd,
        inferred_full_week_cny: inferred_full_week_usd.map(|v| v * usd_to_cny),
        baseline_4w_usd,
        baseline_4w_cny: baseline_4w_usd.map(|v| v * usd_to_cny),
        baseline_sample_count: prior_valid.len(),
        delta_vs_baseline_pct,
        cache_hit_delta_pct,
        status,
        coverage_percent,
        note,
        history_weeks,
    }
}

// ============================================================================
// Decision 4: Anti-Throttle Monitor (Tail-Excluded Baseline + Full-Series Evaluation)
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn compute_anti_throttle(
    provider: ProviderId,
    primary_model: &str,
    service_tier: ServiceTier,
    cycle_events: &[&UsageEvent],
    rolling_7d_events: &[&UsageEvent],
    now_ms: i64,
    throttle_drop_pct: f64,
    consecutive_samples: usize,
) -> AntiThrottleView {
    let matches_target = |ev: &UsageEvent| -> bool {
        ev.model == primary_model
            && (provider == ProviderId::Antigravity || ev.service_tier == service_tier)
    };

    let mut total_requests = 0u64;
    let mut timed_samples = 0u64;
    let mut cycle_tokens = 0u64;
    let mut cycle_secs = 0.0f64;
    let mut cycle_points: Vec<TpsSamplePoint> = Vec::new();

    for ev in cycle_events {
        if !matches_target(ev) {
            continue;
        }
        total_requests += 1;
        if let Some((toks, secs)) = ev.primary_tps_sample() {
            timed_samples += 1;
            cycle_tokens += toks;
            cycle_secs += secs;
            cycle_points.push(TpsSamplePoint {
                timestamp_ms: ev.timestamp_ms,
                model: ev.model.clone(),
                service_tier: ev.service_tier,
                tps: toks as f64 / secs,
                output_tokens: toks,
                duration_secs: secs,
            });
        }
    }
    cycle_points.sort_by_key(|p| p.timestamp_ms);

    let mut history_7d_full: Vec<TpsSamplePoint> = Vec::new();
    for ev in rolling_7d_events {
        if !matches_target(ev) {
            continue;
        }
        if let Some((toks, secs)) = ev.primary_tps_sample() {
            history_7d_full.push(TpsSamplePoint {
                timestamp_ms: ev.timestamp_ms,
                model: ev.model.clone(),
                service_tier: ev.service_tier,
                tps: toks as f64 / secs,
                output_tokens: toks,
                duration_secs: secs,
            });
        }
    }
    history_7d_full.sort_by_key(|p| p.timestamp_ms);

    let cycle_mean_tps = if cycle_secs > 0.0 {
        Some(cycle_tokens as f64 / cycle_secs)
    } else {
        None
    };

    let tail_n = consecutive_samples.max(1);
    let eval_series: &[TpsSamplePoint] = if cycle_points.len() >= tail_n {
        &cycle_points
    } else if !history_7d_full.is_empty() {
        &history_7d_full
    } else {
        &cycle_points
    };

    // Exclude the candidate tail under inspection from the baseline when prior samples exist,
    // so a burst of slow/throttled requests cannot drag down its own baseline!
    let baseline_slice: &[TpsSamplePoint] = if history_7d_full.len() > tail_n {
        &history_7d_full[..history_7d_full.len() - tail_n]
    } else {
        &history_7d_full
    };

    let baseline_7d_tps = weighted_mean_tps(baseline_slice);
    let (baseline_7d_p50_tps, baseline_7d_p90_tps) = compute_percentiles(baseline_slice);

    let last_pt = eval_series.last();
    let last_tps = last_pt.map(|p| p.tps);
    let last_tps_at_ms = last_pt.map(|p| p.timestamp_ms);
    let last_tps_is_stale = last_tps_at_ms.is_some_and(|ts| now_ms - ts > SNAPSHOT_FRESHNESS_MS);

    let delta_vs_baseline_pct = match (last_tps, baseline_7d_tps) {
        (Some(last), Some(base)) if base > 0.1 => Some(((last - base) / base) * 100.0),
        _ => None,
    };

    // Evaluate status on FULL `eval_series` (not the 10-point display Sparkline) so `tail_n > 10` works!
    let status = evaluate_throttle_status(eval_series, baseline_7d_tps, throttle_drop_pct, tail_n);

    let spark_skip = eval_series.len().saturating_sub(10);
    let recent_sparkline = eval_series[spark_skip..].to_vec();

    let mut history_7d_samples = history_7d_full;
    if history_7d_samples.len() > 120 {
        let drop = history_7d_samples.len() - 120;
        history_7d_samples.drain(0..drop);
    }

    AntiThrottleView {
        primary_model: primary_model.to_string(),
        service_tier,
        last_tps,
        last_tps_at_ms,
        last_tps_is_stale,
        cycle_mean_tps,
        baseline_7d_tps,
        baseline_7d_p50_tps,
        baseline_7d_p90_tps,
        delta_vs_baseline_pct,
        timed_samples,
        total_requests,
        status,
        recent_sparkline,
        history_7d_samples,
    }
}

pub fn weighted_mean_tps(samples: &[TpsSamplePoint]) -> Option<f64> {
    weighted_tps(samples.iter().map(|s| (s.output_tokens, s.duration_secs)))
}

pub(crate) fn weighted_tps(samples: impl Iterator<Item = (u64, f64)>) -> Option<f64> {
    let mut toks = 0u64;
    let mut secs = 0.0f64;
    for (tokens, seconds) in samples {
        toks = toks.saturating_add(tokens);
        secs += seconds;
    }
    if secs > 0.0 && toks > 0 {
        Some(toks as f64 / secs)
    } else {
        None
    }
}

pub fn evaluate_throttle_status(
    samples: &[TpsSamplePoint],
    baseline_7d_tps: Option<f64>,
    throttle_drop_pct: f64,
    consecutive_samples: usize,
) -> ThrottleStatus {
    if samples.is_empty() {
        return ThrottleStatus::NoData;
    }
    let Some(base) = baseline_7d_tps.filter(|b| *b > 1.0) else {
        return ThrottleStatus::Normal;
    };
    let need = consecutive_samples.max(1);
    let tail_n = need.min(samples.len());
    let tail = &samples[samples.len() - tail_n..];
    let latest_tps = samples.last().map(|p| p.tps).unwrap_or(base);
    let throttle_ratio = (100.0 - throttle_drop_pct.clamp(10.0, 90.0)) / 100.0;
    let slow_ratio = (throttle_ratio + 0.15).min(0.85);

    // Sustained throttling requires ALL `need` consecutive recent samples to be throttled AND
    // contiguous (no stale idle gap > 5m inside the burst). Recovery on the latest sample clears throttling!
    let all_tail_throttled =
        tail.len() >= need && tail.iter().all(|p| p.tps <= base * throttle_ratio);
    let tail_contiguous = tail
        .windows(2)
        .all(|w| w[1].timestamp_ms - w[0].timestamp_ms <= SNAPSHOT_FRESHNESS_MS);

    if all_tail_throttled && tail_contiguous {
        ThrottleStatus::Throttled
    } else if latest_tps <= base * slow_ratio {
        ThrottleStatus::Slow
    } else {
        ThrottleStatus::Normal
    }
}

fn compute_percentiles(samples: &[TpsSamplePoint]) -> (Option<f64>, Option<f64>) {
    if samples.is_empty() {
        return (None, None);
    }
    let mut vals: Vec<f64> = samples.iter().map(|s| s.tps).collect();
    vals.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| -> f64 {
        let idx = ((vals.len() - 1) as f64 * q).round() as usize;
        vals[idx.min(vals.len() - 1)]
    };
    (Some(at(0.50)), Some(at(0.90)))
}

fn fmt_local_clock(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .map(|dt| dt.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_else(|| "—".to_string())
}

fn fmt_local_short_date(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .map(|dt| dt.with_timezone(&Local).format("%m/%d").to_string())
        .unwrap_or_else(|| "—".to_string())
}

pub fn local_midnight_ms(date: chrono::NaiveDate) -> Option<i64> {
    let naive = date.and_hms_opt(0, 0, 0)?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|dt| dt.timestamp_millis())
}
