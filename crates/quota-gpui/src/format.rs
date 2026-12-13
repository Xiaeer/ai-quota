use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use quota_core::model::{
    CurrencyMode, ForecastStatus, FreshnessState, QuotaCardView, ServiceTier, ThrottleStatus,
};

pub fn format_tokens(n: u64, compact: bool) -> String {
    if !compact || n < 10_000 {
        return format_u64_commas(n);
    }
    let f = n as f64;
    if n >= 1_000_000_000 {
        format!("{:.2}B", f / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.2}M", f / 1_000_000.0)
    } else {
        format!("{:.1}K", f / 1_000.0)
    }
}

pub fn format_u64_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn format_usd(usd: Option<f64>) -> String {
    let Some(v) = usd.filter(|v| v.is_finite()) else {
        return "—".to_string();
    };
    if v > 0.0 && v < 0.0001 {
        "<$0.0001".to_string()
    } else if v > 0.0 && v < 0.01 {
        format!("${v:.4}")
    } else {
        format!("${v:.2}")
    }
}

pub fn format_cny(cny: Option<f64>) -> String {
    let Some(v) = cny.filter(|v| v.is_finite()) else {
        return "—".to_string();
    };
    if v >= 100.0 {
        format!("¥{}", format_u64_commas(v.round().max(0.0) as u64))
    } else {
        format!("¥{v:.1}")
    }
}

pub fn format_money(usd: Option<f64>, cny: Option<f64>, mode: CurrencyMode) -> String {
    let Some(u) = usd.filter(|v| v.is_finite()) else {
        return "—".to_string();
    };
    let c = cny.filter(|v| v.is_finite()).unwrap_or(u * 7.25);
    match mode {
        CurrencyMode::Usd => format_usd(Some(u)),
        CurrencyMode::Cny => format_cny(Some(c)),
        CurrencyMode::Both => format!("{} ({})", format_usd(Some(u)), format_cny(Some(c))),
    }
}

pub fn seconds_until(reset_at_ms: Option<i64>, now_ms: i64) -> Option<i64> {
    reset_at_ms.map(|r| ((r - now_ms) as f64 / 1000.0).ceil().max(0.0) as i64)
}

pub fn format_duration_short(total_secs: Option<i64>) -> String {
    let Some(s) = total_secs else {
        return "—".to_string();
    };
    if s <= 0 {
        return "已到重置点".to_string();
    }
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let mins = (s % 3_600) / 60;
    if days > 0 {
        format!("{days}天{hours}h")
    } else if hours > 0 {
        format!("{hours}h{mins}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        format!("{s}s")
    }
}

pub fn format_countdown(seconds: Option<i64>) -> String {
    let Some(s) = seconds else {
        return "—".to_string();
    };
    let s = s.max(0);
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let minutes = (s % 3_600) / 60;
    let secs = s % 60;
    let clock = format!("{hours:02}:{minutes:02}:{secs:02}");
    if days > 0 {
        format!("{days}天{clock}")
    } else {
        clock
    }
}

pub fn format_reset_clock(reset_at_ms: Option<i64>) -> String {
    let Some(ms) = reset_at_ms.filter(|&v| v > 0) else {
        return String::new();
    };
    let Some(utc) = DateTime::<Utc>::from_timestamp_millis(ms) else {
        return String::new();
    };
    let dt = utc.with_timezone(&Local);
    let now = Local::now();
    let clock = format!("{:02}:{:02}", dt.hour(), dt.minute());
    if dt.date_naive() == now.date_naive() {
        clock
    } else {
        let weekday = match dt.weekday() {
            chrono::Weekday::Sun => "周日",
            chrono::Weekday::Mon => "周一",
            chrono::Weekday::Tue => "周二",
            chrono::Weekday::Wed => "周三",
            chrono::Weekday::Thu => "周四",
            chrono::Weekday::Fri => "周五",
            chrono::Weekday::Sat => "周六",
        };
        format!("{weekday} {clock}")
    }
}

pub fn format_time_clock(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .map(|dt| {
            let local = dt.with_timezone(&Local);
            format!(
                "{:02}:{:02}:{:02}",
                local.hour(),
                local.minute(),
                local.second()
            )
        })
        .unwrap_or_else(|| "—".to_string())
}

pub fn format_signed_pct(v: Option<f64>) -> String {
    let Some(v) = v.filter(|v| v.is_finite()) else {
        return "—".to_string();
    };
    if v > 0.0 {
        format!("+{v:.1}%")
    } else {
        format!("{v:.1}%")
    }
}

pub fn format_tps(v: Option<f64>) -> String {
    let Some(v) = v.filter(|v| v.is_finite()) else {
        return "—".to_string();
    };
    if v >= 1_000.0 {
        format_tokens(v.round() as u64, true)
    } else {
        format!("{v:.1}")
    }
}

pub fn is_old_tps(last_at_ms: Option<i64>, now_ms: i64) -> bool {
    last_at_ms.is_some_and(|ts| now_ms - ts > 300_000)
}

pub fn freshness_label(state: FreshnessState) -> &'static str {
    match state {
        FreshnessState::Live => "实时",
        FreshnessState::Stale => "旧快照",
        FreshnessState::Expired => "旧窗口",
        FreshnessState::OfflineEstimated => "离线估算",
        FreshnessState::Empty => "暂无数据",
    }
}

pub fn throttle_label(status: ThrottleStatus) -> &'static str {
    match status {
        ThrottleStatus::Throttled => "疑似限速",
        ThrottleStatus::Slow => "偏慢",
        ThrottleStatus::Normal => "速度正常",
        ThrottleStatus::NoData => "无计时",
    }
}

pub fn tier_label(tier: ServiceTier) -> &'static str {
    match tier {
        ServiceTier::Standard => "Standard",
        ServiceTier::Fast => "Fast",
        ServiceTier::Ultrafast => "Ultrafast",
        ServiceTier::Flex => "Flex",
        ServiceTier::Unknown => "Unknown",
    }
}

pub fn forecast_label(card: &QuotaCardView) -> Option<String> {
    let forecast = &card.forecast;
    match forecast.status {
        ForecastStatus::Estimated => {
            let at = format_reset_clock(forecast.estimated_exhausted_at_ms);
            let mut parts = vec!["预计耗尽".to_string()];
            if !at.is_empty() {
                parts.push(at);
            }
            if let Some(rate) = forecast.percentage_points_per_hour {
                parts.push(format!("{rate:.1}%/h"));
            }
            Some(parts.join(" "))
        }
        ForecastStatus::ResetsFirst => Some("重置早于耗尽".to_string()),
        ForecastStatus::Exhausted => Some("已耗尽".to_string()),
        ForecastStatus::NoConsumption => Some("暂无消耗".to_string()),
        ForecastStatus::InsufficientData => Some("样本不足".to_string()),
        ForecastStatus::Stale | ForecastStatus::Expired | ForecastStatus::Unavailable => None,
    }
}

pub fn effective_freshness(card: &QuotaCardView, now_ms: i64) -> FreshnessState {
    if !card.is_estimated && card.reset_at_ms.is_some_and(|r| r <= now_ms) {
        FreshnessState::Expired
    } else if card.freshness == FreshnessState::Live
        && card
            .observed_at_ms
            .is_some_and(|obs| now_ms - obs > 300_000)
    {
        FreshnessState::Stale
    } else {
        card.freshness
    }
}

pub fn next_currency(mode: CurrencyMode) -> CurrencyMode {
    match mode {
        CurrencyMode::Both => CurrencyMode::Usd,
        CurrencyMode::Usd => CurrencyMode::Cny,
        CurrencyMode::Cny => CurrencyMode::Both,
    }
}

pub fn currency_short_label(mode: CurrencyMode) -> &'static str {
    match mode {
        CurrencyMode::Both => "$/¥",
        CurrencyMode::Usd => "$",
        CurrencyMode::Cny => "¥",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_tokens_currency_and_durations_consistently() {
        assert_eq!(format_tokens(9_500, true), "9,500");
        assert_eq!(format_tokens(12_340, true), "12.3K");
        assert_eq!(format_tokens(2_500_000, true), "2.50M");
        assert_eq!(format_usd(Some(0.00005)), "<$0.0001");
        assert_eq!(format_usd(Some(0.0042)), "$0.0042");
        assert_eq!(format_usd(Some(12.345)), "$12.35");
        assert_eq!(format_cny(Some(123.6)), "¥124");
        assert_eq!(format_cny(Some(12.34)), "¥12.3");
        assert_eq!(format_countdown(Some(3_661)), "01:01:01");
        assert_eq!(format_duration_short(Some(7_500)), "2h5m");
    }
}
