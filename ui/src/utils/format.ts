import type { CurrencyMode, FreshnessState, PricingRateTuple, QuotaCardView, ThrottleStatus } from "../types/quota";

export const pricingFields: { key: keyof PricingRateTuple; label: string }[] = [
  { key: "inputPerM", label: "输入" },
  { key: "cacheReadPerM", label: "缓存读" },
  { key: "cacheWritePerM", label: "缓存写" },
  { key: "outputPerM", label: "输出" },
];

export function formatTokens(n: number | null | undefined, compact = true): string {
  if (n === null || n === undefined || !Number.isFinite(n)) return "—";
  if (!compact || n < 10_000) return Math.round(n).toLocaleString("en-US");
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(2)}B`;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  return `${(n / 1_000).toFixed(1)}K`;
}

export function formatUsd(usd: number | null | undefined): string {
  if (usd === null || usd === undefined || !Number.isFinite(usd)) return "—";
  if (usd > 0 && usd < 0.0001) return "<$0.0001";
  if (usd > 0 && usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

export function formatCny(cny: number | null | undefined): string {
  if (cny === null || cny === undefined || !Number.isFinite(cny)) return "—";
  if (cny >= 100) return `¥${Math.round(cny).toLocaleString("en-US")}`;
  return `¥${cny.toFixed(1)}`;
}

export function formatMoney(
  usd: number | null | undefined,
  cny: number | null | undefined,
  mode: CurrencyMode,
): string {
  if (usd === null || usd === undefined) return "—";
  if (mode === "usd") return formatUsd(usd);
  if (mode === "cny") return formatCny(cny ?? usd * 7.25);
  return `${formatUsd(usd)} (${formatCny(cny ?? usd * 7.25)})`;
}

export function formatDurationShort(totalSecs: number | null | undefined): string {
  if (totalSecs === null || totalSecs === undefined || !Number.isFinite(totalSecs)) return "—";
  if (totalSecs <= 0) return "已到重置点";
  const days = Math.floor(totalSecs / 86_400);
  const hours = Math.floor((totalSecs % 86_400) / 3_600);
  const mins = Math.floor((totalSecs % 3_600) / 60);
  if (days > 0) return `${days}天${hours}h`;
  if (hours > 0) return `${hours}h${mins}m`;
  if (mins > 0) return `${mins}m`;
  return `${Math.floor(totalSecs)}s`;
}

export function secondsUntil(resetAtMs: number | null, nowMs: number): number | null {
  return resetAtMs === null ? null : Math.max(0, Math.ceil((resetAtMs - nowMs) / 1_000));
}

export function formatCountdown(seconds: number | null): string {
  if (seconds === null) return "—";
  const days = Math.floor(seconds / 86_400);
  const hours = Math.floor((seconds % 86_400) / 3_600);
  const minutes = Math.floor((seconds % 3_600) / 60);
  const clock = [hours, minutes, seconds % 60].map((n) => String(n).padStart(2, "0")).join(":");
  return days > 0 ? `${days}天${clock}` : clock;
}

export function isOldTps(lastAtMs: number | null, nowMs: number): boolean {
  return lastAtMs !== null && nowMs - lastAtMs > 300_000;
}

export function formatResetClock(resetAtMs: number | null | undefined): string {
  if (!resetAtMs) return "";
  const d = new Date(resetAtMs);
  const now = new Date();
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  if (sameDay) return `${hh}:${mm}`;
  const weekdays = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
  return `${weekdays[d.getDay()]} ${hh}:${mm}`;
}

export function formatRelativeAge(ageSecs: number | null | undefined): string {
  if (ageSecs === null || ageSecs === undefined) return "暂无快照";
  if (ageSecs < 60) return `${ageSecs}秒前`;
  if (ageSecs < 3_600) return `${Math.floor(ageSecs / 60)}分钟前`;
  if (ageSecs < 86_400) return `${Math.floor(ageSecs / 3_600)}小时前`;
  return `${Math.floor(ageSecs / 86_400)}天前`;
}

export function formatTimeClock(tsMs: number): string {
  const d = new Date(tsMs);
  return d.toLocaleTimeString("zh-CN", { hour12: false });
}

export function formatSignedPct(v: number | null | undefined): string {
  if (v === null || v === undefined || !Number.isFinite(v)) return "—";
  const sign = v > 0 ? "+" : "";
  return `${sign}${v.toFixed(1)}%`;
}

export function freshnessBadge(state: FreshnessState): { label: string; color: string } {
  switch (state) {
    case "live":
      return { label: "实时", color: "text-quota-good" };
    case "stale":
      return { label: "旧快照", color: "text-quota-warn" };
    case "expired":
      return { label: "旧窗口", color: "text-quota-warn" };
    case "offline-estimated":
      return { label: "离线估算", color: "text-quota-info" };
    case "empty":
      return { label: "暂无数据", color: "text-quota-secondary" };
  }
}

export function quotaBarColor(card: QuotaCardView): string {
  if (card.freshness === "expired" || card.freshness === "stale") {
    return "from-amber-500/75 to-amber-400/75";
  }
  const rem = card.remainingPercent;
  if (rem === null) return "from-slate-400 to-slate-400";
  if (rem <= 15 || card.forecast.status === "exhausted") {
    return "from-red-600 to-red-500";
  }
  if (rem <= 40) {
    return "from-amber-500 to-amber-400";
  }
  return "from-emerald-500 to-teal-500";
}

export function quotaTextColor(card: QuotaCardView): string {
  if (card.freshness === "expired" || card.freshness === "stale") {
    return "text-quota-warn";
  }
  const rem = card.remainingPercent;
  if (rem === null) return "text-quota-secondary";
  if (rem <= 15 || card.forecast.status === "exhausted") return "text-quota-danger";
  if (rem <= 40) return "text-quota-warn";
  return "text-quota-good";
}

export function forecastTextColor(card: QuotaCardView, nowMs: number): string {
  if (card.forecast.status === "exhausted") return "text-quota-danger font-medium";
  if (card.forecast.status === "estimated") {
    const rem = card.remainingPercent;
    const msLeft = card.forecast.estimatedExhaustedAtMs === null
      ? null
      : card.forecast.estimatedExhaustedAtMs - nowMs;
    if ((rem !== null && rem <= 20) || (msLeft !== null && msLeft <= 3_600_000)) {
      return "text-quota-danger font-medium";
    }
    return "text-quota-warn";
  }
  return "text-quota-secondary";
}

export function throttleBadge(status: ThrottleStatus): { label: string; className: string } {
  switch (status) {
    case "throttled":
      return {
        label: "疑似限速",
        className: "bg-red-500/12 text-quota-danger border-red-500/25",
      };
    case "slow":
      return {
        label: "偏慢",
        className: "bg-amber-500/12 text-quota-warn border-amber-500/25",
      };
    case "normal":
      return {
        label: "速度正常",
        className: "bg-emerald-500/12 text-quota-good border-emerald-500/25",
      };
    case "no-data":
      return {
        label: "无计时",
        className: "bg-transparent text-quota-secondary border-quota-border",
      };
  }
}
