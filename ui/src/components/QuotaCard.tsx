import { Clock } from "lucide-react";
import type { FreshnessState, QuotaCardView } from "../types/quota";
import {
  forecastTextColor,
  formatCountdown,
  formatResetClock,
  quotaBarColor,
  quotaTextColor,
  secondsUntil,
} from "../utils/format";

interface QuotaCardProps {
  title: string;
  card: QuotaCardView | null;
  now?: number;
  showForecast?: boolean;
}

function forecastLabel(card: QuotaCardView): string | null {
  const forecast = card.forecast;
  switch (forecast.status) {
    case "estimated": {
      const at = formatResetClock(forecast.estimatedExhaustedAtMs);
      const rate = forecast.percentagePointsPerHour;
      return ["预计耗尽", at, rate === null ? null : rate.toFixed(1) + "%/h"].filter(Boolean).join(" ");
    }
    case "resets-first": return "重置早于耗尽";
    case "exhausted": return "已耗尽";
    case "no-consumption": return "暂无消耗";
    case "insufficient-data": return "样本不足";
    case "stale":
    case "expired":
    case "unavailable": return null;
  }
}

export function QuotaCard({ title, card, now = Date.now(), showForecast = false }: QuotaCardProps) {
  if (!card || card.disabled) {
    return (
      <div className="rounded-lg border border-quota-inner bg-quota-surface px-2.5 py-1.5">
        <div className="flex items-center justify-between gap-1">
          <span className="truncate text-[13px] font-medium text-quota-secondary">{title}</span>
          <span className="num-tabular text-sm text-quota-muted">—</span>
        </div>
        <div className="mt-1.5 h-1.5 w-full rounded-full bg-quota-track" />
        <div className="mt-1 text-xs text-quota-secondary">
          {card?.disabled ? "额度窗口未启用" : "暂无本地快照"}
        </div>
      </div>
    );
  }

  let freshness: FreshnessState = card.freshness;
  if (!card.isEstimated && card.resetAtMs !== null && card.resetAtMs <= now) {
    freshness = "expired";
  } else if (freshness === "live" && card.observedAtMs !== null && now - card.observedAtMs > 300_000) {
    freshness = "stale";
  }
  const expired = freshness === "expired";
  const old = expired || freshness === "stale";
  const badge = expired ? "旧窗口" : old ? "旧快照" : card.isEstimated ? "预算估算" : null;
  const effective = { ...card, freshness };
  const pct = card.remainingPercent;
  const reset = formatCountdown(secondsUntil(card.resetAtMs, now));
  const resetClock = formatResetClock(card.resetAtMs);
  const forecast = showForecast && !old ? forecastLabel(card) : null;

  return (
    <div className="min-w-0 rounded-lg border border-quota-inner bg-quota-surface px-2.5 py-1.5">
      <div className="flex items-center justify-between gap-1">
        <div className="flex min-w-0 items-center gap-1">
          <span className="truncate text-[13px] font-medium text-quota-secondary">{title}</span>
          {badge && (
            <span className="shrink-0 rounded bg-amber-500/12 px-1 text-[11px] text-quota-warn">{badge}</span>
          )}
        </div>
        <span className={`num-tabular shrink-0 text-base font-bold ${quotaTextColor(effective)}`}>
          {pct === null ? "—" : pct.toFixed(1) + "%"}
        </span>
      </div>
      <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-quota-track">
        <div className={`h-full rounded-full bg-gradient-to-r ${quotaBarColor(effective)}`} style={{ width: (pct ?? 0) + "%" }} />
      </div>
      <div className="num-tabular mt-1.5 flex min-w-0 items-center justify-between gap-1 text-xs text-quota-secondary">
        <span className="inline-flex min-w-0 items-center gap-1">
          <Clock className="h-3 w-3 shrink-0 text-quota-muted" />
          <span className="truncate">{expired ? "已重置 · 待新快照" : reset}</span>
        </span>
        {resetClock && !expired && <span className="shrink-0 text-quota-muted">{resetClock}</span>}
      </div>
      {forecast && (
        <div
          className={`num-tabular mt-0.5 truncate text-xs ${forecastTextColor(effective, now)}`}
          title={card.forecast.summaryText}
        >
          {forecast}
        </div>
      )}
    </div>
  );
}
