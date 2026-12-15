import { Fragment, useMemo, useState } from "react";
import { ChevronDown } from "lucide-react";
import {
  Bar, BarChart, CartesianGrid, ComposedChart, Legend, Line, ReferenceArea,
  ReferenceLine, ResponsiveContainer, Tooltip, XAxis, YAxis,
} from "recharts";
import type {
  AntiNerfStatus,
  CurrencyMode,
  DashboardViewModel,
  ProviderView,
  ServiceTier,
  WeeklyCycleModelShare,
  WeeklyCyclePoint,
} from "../types/quota";
import { formatMoney, formatSignedPct, formatTokens, throttleBadge } from "../utils/format";

const dayMs = 86_400_000;
const gridColor = "var(--chart-grid)";
const axisTick = { fill: "var(--chart-axis)", fontSize: 12 };
const legendStyle = { fontSize: 13 };
const tooltipStyle = {
  backgroundColor: "var(--chart-tooltip-bg)",
  border: "1px solid var(--chart-tooltip-border)",
  borderRadius: 10,
  fontSize: 13,
  color: "var(--text-primary)",
  boxShadow: "0 8px 24px rgba(15, 23, 42, 0.14)",
};
const tooltipItemStyle = { color: "var(--text-primary)" };
const tooltipLabelStyle = { color: "var(--text-secondary)", marginBottom: 4 };
const selectClass = "max-w-full rounded-lg border border-quota-border bg-quota-select px-2.5 py-1.5 text-sm text-quota-primary";

type ChartProps = { vm: DashboardViewModel; currency: CurrencyMode };

function dateMs(date: string) {
  // These are civil dates from the host. UTC arithmetic keeps each grid cell one day across DST.
  return Date.parse(date + "T00:00:00Z");
}

function datesEndingOn(date: string, length: number) {
  const end = dateMs(date);
  return Array.from({ length }, (_, index) => new Date(end - (length - 1 - index) * dayMs).toISOString().slice(0, 10));
}

function chartMoney(currency: CurrencyMode, fx: number) {
  const factor = currency === "cny" ? fx : 1;
  const unit = currency === "cny" ? "CNY" : "USD";
  const label = (value: number) => (currency === "cny" ? "¥" : "$") + Number(value.toPrecision(3)).toLocaleString("en-US");
  const tooltip = (value: unknown) => {
    const amount = Number(value);
    return formatMoney(amount / factor, amount * (fx / factor), currency);
  };
  return { factor, unit, label, tooltip };
}

export function SpendingTrend({ vm, currency }: ChartProps) {
  const [days, setDays] = useState<14 | 30>(30);
  const money = chartMoney(currency, vm.usdToCny);
  const data = useMemo(() => {
    const source = new Map(vm.combined.combinedDaily.map((point) => [point.date, point]));
    return datesEndingOn(vm.localDate, days).map((date) => {
      const point = source.get(date);
      return {
        date,
        antigravity: point ? point.antigravityUsd * money.factor : 0,
        codex: point ? point.codexUsd * money.factor : 0,
        recorded: point !== undefined,
      };
    });
  }, [vm.combined.combinedDaily, vm.localDate, money.factor, days]);
  return (
    <section className="glass-card min-w-0 rounded-xl p-5">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-base font-semibold text-quota-primary">近 {days} 天 API 等效消耗趋势 ({money.unit})</h2>
        <div role="group" aria-label="消耗趋势日期范围" className="flex gap-1">
          {([14, 30] as const).map((period) => (
            <button key={period} type="button" aria-pressed={days === period} onClick={() => setDays(period)}
              className={"rounded-md px-3 py-1 text-[13px] font-medium cursor-pointer transition-colors " + (days === period ? "bg-quota-agy-soft text-quota-agy-text" : "text-quota-secondary hover:text-quota-primary")}>
              {period} 天
            </button>
          ))}
        </div>
      </div>
      <div className="h-64">
        {data.some((point) => point.recorded) ? (
          <ResponsiveContainer width="100%" height="100%">
            <BarChart data={data}>
              <CartesianGrid strokeDasharray="3 3" stroke={gridColor} />
              <XAxis dataKey="date" tick={axisTick} tickFormatter={(date: string) => date.slice(5)} />
              <YAxis tick={axisTick} tickFormatter={money.label} />
              <Tooltip
                cursor={{ fill: "var(--bg-surface)" }}
                contentStyle={tooltipStyle}
                itemStyle={tooltipItemStyle}
                labelStyle={tooltipLabelStyle}
                formatter={money.tooltip}
              />
              <Legend wrapperStyle={legendStyle} />
              {vm.providers.filter((provider) => provider.enabled).map((provider, index, list) => (
                <Bar key={provider.provider} stackId="spend" dataKey={provider.provider} name={provider.displayName}
                  radius={index === list.length - 1 ? [5, 5, 0, 0] : [0, 0, 0, 0]}
                  fill={provider.provider === "antigravity" ? "var(--chart-bar-agy)" : "var(--chart-bar-cdx)"} isAnimationActive={false} />
              ))}
            </BarChart>
          </ResponsiveContainer>
        ) : <EmptyChart text={"近 " + days + " 天暂无本地用量记录"} />}
      </div>
    </section>
  );
}

export function ProviderAnalytics({ vm, currency, provider }: ChartProps & { provider: ProviderView }) {
  return (
    <>
      <WeeklyCapacity provider={provider} fx={vm.usdToCny} currency={currency} />
      <TpsTimeline provider={provider} />
      <DailyHeatmap vm={vm} provider={provider} currency={currency} />
      <WeeklyBill vm={vm} provider={provider} currency={currency} />
    </>
  );
}

function antiNerfBadge(status: AntiNerfStatus): { label: string; className: string } {
  switch (status) {
    case "tightening":
      return { label: "疑似降额", className: "border-red-500/25 bg-red-500/12 text-quota-danger" };
    case "generous":
      return { label: "额度宽松", className: "border-emerald-500/25 bg-emerald-500/12 text-quota-good" };
    case "normal":
      return { label: "额度正常", className: "border-emerald-500/25 bg-emerald-500/12 text-quota-good" };
    case "insufficient":
      return { label: "基线建档中", className: "border-quota-inner bg-quota-surface text-quota-secondary" };
  }
}

function formatCycleShortDate(ms: number, includeYear: boolean) {
  const d = new Date(ms);
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  const prefix = includeYear ? `${String(d.getFullYear()).slice(-2)}/` : "";
  return `${prefix}${mm}/${dd}`;
}

function formatCycleShortRange(startMs: number, endMs: number) {
  const includeYear = new Date(startMs).getFullYear() !== new Date(endMs).getFullYear();
  return `${formatCycleShortDate(startMs, includeYear)} ~ ${formatCycleShortDate(endMs, includeYear)}`;
}

function formatCycleDatePart(ms: number, includeYear: boolean) {
  const d = new Date(ms);
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  const hh = String(d.getHours()).padStart(2, "0");
  const min = String(d.getMinutes()).padStart(2, "0");
  const prefix = includeYear ? `${String(d.getFullYear()).slice(-2)}/` : "";
  return `${prefix}${mm}/${dd} ${hh}:${min}`;
}

function formatCycleRange(startMs: number, endMs: number) {
  const includeYear = new Date(startMs).getFullYear() !== new Date(endMs).getFullYear();
  return `${formatCycleDatePart(startMs, includeYear)} ~ ${formatCycleDatePart(endMs, includeYear)}`;
}

function formatFullCycleRange(startMs: number, endMs: number) {
  const opts: Intl.DateTimeFormatOptions = {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  };
  return `${new Date(startMs).toLocaleString("zh-CN", opts)} ~ ${new Date(endMs).toLocaleString("zh-CN", opts)}`;
}

function formatUnitPrice(usdPerM: number | null, fx: number, currency: CurrencyMode) {
  if (usdPerM === null || !Number.isFinite(usdPerM)) return "—";
  if (currency === "cny") {
    const cny = usdPerM * fx;
    return `¥${cny >= 10 ? cny.toFixed(1) : cny.toFixed(2)}/M`;
  }
  return `$${usdPerM >= 10 ? usdPerM.toFixed(1) : usdPerM.toFixed(2)}/M`;
}

function formatModelLabel(model: WeeklyCycleModelShare) {
  const tierSuffix =
    model.serviceTier !== "standard" && model.serviceTier !== "unknown"
      ? ` (${model.serviceTier})`
      : "";
  return `${model.displayName}${tierSuffix}`;
}

function summarizeModelsCompact(models: WeeklyCycleModelShare[]) {
  if (models.length === 0) return "";
  return models
    .slice(0, 2)
    .map((m) => `${formatModelLabel(m)} ${Math.round(m.costSharePct)}%`)
    .join(" · ");
}

interface CycleChartRow extends WeeklyCyclePoint {
  fullWeekCost: number | null;
  usedTokens: number;
  inferredFullWeekTokens: number | null;
  chartFullWeekTokens: number | null;
  hasTotalTokens: boolean;
  hasInferredTotalTokens: boolean;
  isEarlyReset: boolean;
  unitPriceUsdPerM: number | null;
  unitPriceChart: number | null;
  isHighUnitPrice: boolean;
  cycleModels: WeeklyCycleModelShare[];
  modelSummary: string;
}

function WeeklyCycleTooltip({
  active,
  payload,
  currency,
  fx,
}: {
  active?: boolean;
  payload?: Array<{ payload?: CycleChartRow }>;
  currency: CurrencyMode;
  fx: number;
}) {
  const row = active ? payload?.[0]?.payload : undefined;
  if (!row) return null;
  const outputTokens = row.usedOutputTokens ?? (row.hasTotalTokens
    ? Math.max(0, row.usedTokens - row.usedInputTokens)
    : null);
  return (
    <div style={tooltipStyle} className="min-w-64 space-y-1.5 px-3 py-2.5 text-xs num-tabular">
      <div className="flex items-center justify-between gap-2 border-b border-quota-inner pb-1.5">
        <span className="font-medium text-quota-primary">{formatCycleRange(row.cycleStartMs, row.cycleEndMs)}</span>
        <span className="rounded-md bg-quota-surface px-1.5 py-0.5 text-[11px] text-quota-secondary">
          {row.planTier && `${row.planTier.toUpperCase()} · `}{row.isCurrent ? "进行中" : "已归档"}
        </span>
      </div>
      <dl className="space-y-1">
        <div className="flex items-center justify-between gap-4">
          <dt className="text-quota-secondary">已用额度</dt>
          <dd className="font-semibold text-quota-primary">
            {row.maxUsedPercent.toFixed(1)}%
            {row.requests != null && (
              <span className="ml-1 font-normal text-[11px] text-quota-muted">
                ({formatTokens(row.requests, false)} 次)
              </span>
            )}
          </dd>
        </div>
        <div className="flex items-center justify-between gap-4">
          <dt className="text-quota-secondary">等价估值</dt>
          <dd className="text-quota-primary">{formatMoney(row.usedCostUsd, row.usedCostUsd * fx, currency)}</dd>
        </div>
        <div className="flex items-center justify-between gap-4">
          <dt className="text-quota-secondary">反推 100% 周估值</dt>
          <dd className="font-semibold text-quota-primary">
            {row.inferredFullWeekUsd !== null
              ? formatMoney(row.inferredFullWeekUsd, row.inferredFullWeekUsd * fx, currency)
              : "待校准"}
          </dd>
        </div>
        <div className="flex items-center justify-between gap-4">
          <dt className="text-quota-secondary">{row.hasTotalTokens ? "已用 Token" : "已用输入 Token"}</dt>
          <dd className="text-quota-primary">
            {formatTokens(row.usedTokens)}
            {outputTokens !== null && (
              <span className="ml-1 text-[11px] text-quota-muted">
                (入 {formatTokens(row.usedInputTokens)} / 出 {formatTokens(outputTokens)})
              </span>
            )}
          </dd>
        </div>
        <div className="flex items-center justify-between gap-4">
          <dt className="text-quota-secondary">{row.hasInferredTotalTokens ? "反推满周总 Token" : "反推满周输入 Token"}</dt>
          <dd className="font-semibold text-quota-info">
            {row.inferredFullWeekTokens !== null ? formatTokens(row.inferredFullWeekTokens) : "待校准"}
          </dd>
        </div>
        {row.unitPriceUsdPerM !== null && (
          <div className="flex items-center justify-between gap-4">
            <dt className="text-quota-secondary">综合均价</dt>
            <dd className={"font-medium " + (row.isHighUnitPrice ? "text-quota-warn" : "text-quota-primary")}>
              {formatUnitPrice(row.unitPriceUsdPerM, fx, currency)}
              {row.isHighUnitPrice && <span className="ml-1 text-[11px]">高单价</span>}
            </dd>
          </div>
        )}
        <div className="flex items-center justify-between gap-4">
          <dt className="text-quota-secondary">缓存命中率</dt>
          <dd className="font-semibold text-quota-good">{row.cacheHitRatePct.toFixed(1)}%</dd>
        </div>
      </dl>
      {row.cycleModels.length > 0 && (
        <div className="border-t border-quota-inner pt-1.5">
          <div className="mb-1 text-[11px] text-quota-muted">模型费用占比</div>
          <div className="space-y-0.5">
            {row.cycleModels.slice(0, 3).map((m) => (
              <div key={`${m.modelId}:${m.serviceTier}`} className="flex items-center justify-between gap-3">
                <span className="max-w-40 truncate text-quota-secondary">{formatModelLabel(m)}</span>
                <span className="text-quota-primary">{m.costSharePct.toFixed(0)}%</span>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

function CycleDetailDrawer({
  row,
  fx,
  currency,
}: {
  row: CycleChartRow;
  fx: number;
  currency: CurrencyMode;
}) {
  const hasAtomic =
    row.usedUncachedInputTokens != null ||
    row.usedCacheReadTokens != null ||
    row.usedOutputTokens != null;
  return (
    <div className="space-y-3 rounded-lg border border-quota-inner bg-quota-surface p-3.5 text-xs">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-quota-inner pb-2 text-quota-secondary num-tabular">
        <div className="flex flex-wrap items-center gap-2">
          <span>归档区间：{formatFullCycleRange(row.cycleStartMs, row.cycleEndMs)}</span>
          {row.isEarlyReset && (
            <span className="rounded-md border border-quota-inner bg-quota-card px-1.5 py-0.5 font-sans text-[11px] text-quota-muted">
              提前重置
            </span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-3">
          {row.requests != null && <span>请求 {formatTokens(row.requests, false)} 次</span>}
          {row.unitPriceUsdPerM !== null && (
            <span className={row.isHighUnitPrice ? "font-medium text-quota-warn" : ""}>
              综合均价 {formatUnitPrice(row.unitPriceUsdPerM, fx, currency)}
            </span>
          )}
        </div>
      </div>

      {hasAtomic ? (
        <dl className="grid grid-cols-2 gap-2.5 sm:grid-cols-5 num-tabular">
          <div>
            <dt className="text-quota-muted">未缓存输入</dt>
            <dd className="mt-0.5 font-medium text-quota-primary">{formatTokens(row.usedUncachedInputTokens)}</dd>
          </div>
          <div>
            <dt className="text-quota-muted">缓存读</dt>
            <dd className="mt-0.5 font-medium text-quota-good">{formatTokens(row.usedCacheReadTokens)}</dd>
          </div>
          <div>
            <dt className="text-quota-muted">缓存写</dt>
            <dd className="mt-0.5 font-medium text-quota-primary">{formatTokens(row.usedCacheWriteTokens)}</dd>
          </div>
          <div>
            <dt className="text-quota-muted">总输出</dt>
            <dd className="mt-0.5 font-medium text-quota-primary">{formatTokens(row.usedOutputTokens)}</dd>
          </div>
          <div>
            <dt className="text-quota-muted">其中推理</dt>
            <dd className="mt-0.5 font-medium text-quota-secondary">{formatTokens(row.usedReasoningTokens)}</dd>
          </div>
        </dl>
      ) : (
        <p className="text-quota-secondary">
          该周期为早期归档，仅保存了汇总输入 Token（{formatTokens(row.usedInputTokens, false)}）。
        </p>
      )}

      {row.cycleModels.length > 0 && (
        <div className="space-y-1.5">
          <div className="font-medium text-quota-primary">周期模型构成（解释 Token 与估值差异）</div>
          <div className="overflow-x-auto">
            <table className="w-full whitespace-nowrap text-left text-xs num-tabular">
              <thead className="border-b border-quota-inner text-[11px] text-quota-muted">
                <tr>
                  <th className="py-1.5 pr-3">模型</th>
                  <th className="py-1.5 px-2 text-right">费用占比</th>
                  <th className="py-1.5 px-2 text-right">请求</th>
                  <th className="py-1.5 px-2 text-right">Token（占比）</th>
                  <th className="py-1.5 px-2 text-right">等效估值</th>
                  <th className="py-1.5 pl-2 text-right">均价</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-quota-inner">
                {row.cycleModels.map((m) => {
                  const mUnitPrice =
                    m.totalTokens > 0 && m.costUsd > 0 ? (m.costUsd / m.totalTokens) * 1_000_000 : null;
                  return (
                    <tr key={`${m.modelId}:${m.serviceTier}`}>
                      <td className="py-1.5 pr-3 font-sans text-quota-primary" title={m.modelId}>
                        {formatModelLabel(m)}
                      </td>
                      <td className="py-1.5 px-2 text-right">
                        <div className="inline-flex items-center gap-1.5">
                          <div className="h-1.5 w-12 overflow-hidden rounded-full bg-quota-track">
                            <div
                              className="h-full rounded-full bg-quota-agy"
                              style={{ width: `${Math.min(100, Math.max(2, m.costSharePct))}%` }}
                            />
                          </div>
                          <span className="w-10 text-quota-primary">{m.costSharePct.toFixed(1)}%</span>
                        </div>
                      </td>
                      <td className="py-1.5 px-2 text-right text-quota-secondary">{formatTokens(m.requests, false)}</td>
                      <td className="py-1.5 px-2 text-right text-quota-primary">
                        {formatTokens(m.totalTokens)}
                        <span className="ml-1 text-quota-muted">({m.tokenSharePct.toFixed(0)}%)</span>
                      </td>
                      <td className="py-1.5 px-2 text-right font-medium text-quota-primary">
                        {formatMoney(m.costUsd, m.costUsd * fx, currency)}
                      </td>
                      <td className="py-1.5 pl-2 text-right text-quota-secondary">
                        {formatUnitPrice(mUnitPrice, fx, currency)}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
}

function WeeklyCapacity({ provider, fx, currency }: {
  provider: ProviderView;
  fx: number;
  currency: CurrencyMode;
}) {
  const [lineMetric, setLineMetric] = useState<"tokens" | "unitPrice">("tokens");
  const [expandedCycle, setExpandedCycle] = useState<string>("");
  const chart = provider.antiNerf;
  const money = chartMoney(currency, fx);
  const badge = antiNerfBadge(chart.status);
  const baselineSampleCount = chart.baselineSampleCount ?? (chart.baseline4wUsd !== null ? 1 : 0);

  const { data, chartUsesTotalTokens, highUnitPriceThreshold } = useMemo(() => {
    const usesTotal = chart.historyWeeks.some(
      (point) => point.inferredFullWeekTotalTokens !== null && point.inferredFullWeekTotalTokens !== undefined,
    );
    const raw: CycleChartRow[] = chart.historyWeeks.map((point) => {
      const hasTotalTokens = point.usedTotalTokens !== null && point.usedTotalTokens !== undefined;
      const hasInferredTotalTokens =
        point.inferredFullWeekTotalTokens !== null && point.inferredFullWeekTotalTokens !== undefined;
      const usedTokens = hasTotalTokens ? point.usedTotalTokens! : point.usedInputTokens;
      // Only compute $/1M total-token unit price when total tokens (input + output) are known,
      // so legacy input-only rows are never inflated by dividing total cost by input-only tokens.
      const unitPriceUsdPerM =
        hasTotalTokens && usedTokens > 0 && point.usedCostUsd > 0
          ? (point.usedCostUsd / usedTokens) * 1_000_000
          : null;
      const cycleModels = point.models ?? [];
      const isEarlyReset =
        !point.isCurrent &&
        point.windowMode !== "rolling" &&
        point.cycleEndMs - point.cycleStartMs < 6.5 * dayMs;
      return {
        ...point,
        fullWeekCost: point.inferredFullWeekUsd === null ? null : point.inferredFullWeekUsd * money.factor,
        usedTokens,
        inferredFullWeekTokens: hasInferredTotalTokens
          ? point.inferredFullWeekTotalTokens!
          : point.inferredFullWeekInputTokens,
        chartFullWeekTokens: usesTotal
          ? (point.inferredFullWeekTotalTokens ?? null)
          : point.inferredFullWeekInputTokens,
        hasTotalTokens,
        hasInferredTotalTokens,
        isEarlyReset,
        unitPriceUsdPerM,
        unitPriceChart: unitPriceUsdPerM !== null ? unitPriceUsdPerM * money.factor : null,
        isHighUnitPrice: false,
        cycleModels,
        modelSummary: summarizeModelsCompact(cycleModels),
      };
    });
    const prices = raw
      .map((r) => r.unitPriceUsdPerM)
      .filter((v): v is number => v !== null)
      .sort((a, b) => a - b);
    const medianPrice = prices.length >= 2 ? prices[Math.floor(prices.length / 2)] : null;
    const highUnitPriceThreshold = medianPrice !== null && medianPrice > 1e-6 ? medianPrice * 1.2 : null;
    if (highUnitPriceThreshold !== null) {
      for (const row of raw) {
        if (row.unitPriceUsdPerM !== null && row.unitPriceUsdPerM >= highUnitPriceThreshold) {
          row.isHighUnitPrice = true;
        }
      }
    }
    return { data: raw, chartUsesTotalTokens: usesTotal, highUnitPriceThreshold };
  }, [chart.historyWeeks, money.factor]);

  const hasCost = data.some((point) => point.fullWeekCost !== null);
  const hasCapacity = data.some((point) => point.chartFullWeekTokens !== null);
  const hasUnitPrice = data.some((point) => point.unitPriceChart !== null);
  const baselineLine = chart.baseline4wUsd === null ? null : chart.baseline4wUsd * money.factor;
  // Strictly match the active cycle — never fall back to a past archived cycle for current-cycle KPIs.
  const currentCycle = data.find((point) => point.isCurrent) ?? null;
  const currentQuotaActive =
    provider.weeklyQuota !== null && provider.weeklyQuota.freshness !== "expired";
  const currentUsedPct =
    (currentQuotaActive ? provider.weeklyQuota?.usedPercent : null) ??
    currentCycle?.maxUsedPercent ??
    null;
  const currentUsage = provider.windows.thisWeek;
  const currentInferredTokens =
    currentCycle?.inferredFullWeekTokens ?? provider.capacity.inferredFullWeekInputTokens;
  const currentInferredIsInputOnly =
    currentCycle !== null ? !currentCycle.hasInferredTotalTokens : true;
  const currentUnitPrice =
    currentUsage.totalTokens > 0 && currentUsage.totalCostUsd > 0
      ? (currentUsage.totalCostUsd / currentUsage.totalTokens) * 1_000_000
      : null;
  const currentIsHighUnitPrice = currentUnitPrice !== null && highUnitPriceThreshold !== null &&
    currentUnitPrice >= highUnitPriceThreshold;
  const tableRows = [...data].reverse();
  const barFill = provider.provider === "antigravity" ? "bg-quota-agy" : "bg-quota-cdx";
  const showDot = data.length <= 12 ? { r: 3.5 } : false;
  const tokenLineLabel = chartUsesTotalTokens ? "反推满周总 Token" : "反推满周输入 Token";

  return (
    <section className="glass-card space-y-4 rounded-xl p-5">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-base font-semibold text-quota-primary">防降额雷达 & 历史周周期</h2>
            <span className={"rounded-md border px-2 py-0.5 text-xs font-medium " + badge.className}>
              {badge.label}
            </span>
          </div>
          <p className="mt-1 text-[13px] text-quota-secondary">{chart.note}</p>
        </div>
        <div className="num-tabular text-xs text-quota-muted">
          按官方周额度周期永久归档 · 共 {data.length} 个周期
        </div>
      </div>

      {/* Current Cycle & Baseline KPI Summary */}
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4 num-tabular">
        <div className="rounded-lg border border-quota-inner bg-quota-surface px-3.5 py-2.5">
          <div className="text-xs text-quota-secondary">当前周期已用额度</div>
          <div className="mt-1 text-lg font-bold text-quota-primary">
            {currentUsedPct !== null ? `${currentUsedPct.toFixed(1)}%` : "—"}
          </div>
          <div className="mt-0.5 text-xs text-quota-muted">
            等价 {formatMoney(chart.usedCycleUsd, chart.usedCycleCny, currency)}
          </div>
        </div>

        <div className="rounded-lg border border-quota-inner bg-quota-surface px-3.5 py-2.5">
          <div className="flex items-center justify-between gap-2 text-xs text-quota-secondary">
            <span>反推 100% 周估值</span>
            {chart.deltaVsBaselinePct !== null && (
              <span
                className={
                  "font-medium " +
                  (chart.deltaVsBaselinePct <= -15
                    ? "text-quota-danger"
                    : chart.deltaVsBaselinePct >= 15
                      ? "text-quota-good"
                      : "text-quota-secondary")
                }
              >
                {formatSignedPct(chart.deltaVsBaselinePct)}
              </span>
            )}
          </div>
          <div className="mt-1 text-lg font-bold text-quota-primary">
            {formatMoney(chart.inferredFullWeekUsd, chart.inferredFullWeekCny, currency)}
          </div>
          <div className="mt-0.5 truncate text-xs text-quota-muted">
            {chart.baseline4wUsd !== null
              ? `近${baselineSampleCount}周基线 ${formatMoney(chart.baseline4wUsd, chart.baseline4wCny, currency)}`
              : "暂无历史对比基线"}
          </div>
        </div>

        <div className="rounded-lg border border-quota-inner bg-quota-surface px-3.5 py-2.5">
          <div className="flex items-center justify-between gap-2 text-xs text-quota-secondary">
            <span>当前周期已用 Token</span>
            {currentUnitPrice != null && (
              <span className={currentIsHighUnitPrice ? "font-medium text-quota-warn" : "text-quota-muted"}>
                均 {formatUnitPrice(currentUnitPrice, fx, currency)}
              </span>
            )}
          </div>
          <div className="mt-1 text-lg font-bold text-quota-primary">
            {formatTokens(currentUsage.totalTokens)}
          </div>
          <div className="mt-0.5 text-xs text-quota-good">
            缓存率 {currentUsage.cacheHitRatePct.toFixed(1)}%
            {chart.cacheHitDeltaPct !== null && (
              <span className="ml-1 text-quota-muted">
                ({chart.cacheHitDeltaPct >= 0 ? "+" : ""}{chart.cacheHitDeltaPct.toFixed(1)}pp)
              </span>
            )}
          </div>
        </div>

        <div className="rounded-lg border border-quota-inner bg-quota-surface px-3.5 py-2.5">
          <div className="text-xs text-quota-secondary">
            {currentInferredIsInputOnly ? "反推满周输入 Token" : "反推满周总 Token"}
          </div>
          <div className="mt-1 text-lg font-bold text-quota-info">
            {currentInferredTokens !== null ? formatTokens(currentInferredTokens) : "待校准"}
          </div>
          <div className="mt-0.5 truncate text-xs text-quota-muted" title={currentCycle?.modelSummary || provider.capacity.note}>
            {currentCycle?.modelSummary || (
              currentCycle?.inferredFullWeekInputTokens && currentCycle.inferredFullWeekTotalTokens
                ? `其中满周输入约 ${formatTokens(currentCycle.inferredFullWeekInputTokens)}`
                : provider.capacity.note
            )}
          </div>
        </div>
      </div>

      {data.length > 0 && (!hasCost || !hasCapacity) && (
        <p className="text-[13px] text-quota-secondary">
          {(!hasCost && !hasCapacity) ? "满周金额与总 Token 待校准" : hasCost ? "满周总 Token 待校准" : "满周金额待校准"}
        </p>
      )}

      {/* Trend Chart Header & Metric Toggle */}
      <div className="space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs text-quota-muted">
            满周估值已按各模型单价折算，更能反映真实额度；切换高单价模型时满周 Token 会自然下降
          </span>
          {data.length > 0 && (
            <div
              role="group"
              aria-label="趋势图右轴指标"
              className="inline-flex rounded-lg border border-quota-border bg-quota-surface p-0.5 text-xs"
            >
              <button
                type="button"
                aria-pressed={lineMetric === "tokens"}
                onClick={() => setLineMetric("tokens")}
                className={
                  "rounded-md px-2.5 py-1 font-medium cursor-pointer transition-colors " +
                  (lineMetric === "tokens"
                    ? "bg-quota-agy-soft text-quota-agy-text"
                    : "text-quota-secondary hover:text-quota-primary")
                }
              >
                {chartUsesTotalTokens ? "满周总 Token" : "满周输入 Token"}
              </button>
              <button
                type="button"
                aria-pressed={lineMetric === "unitPrice"}
                onClick={() => setLineMetric("unitPrice")}
                className={
                  "rounded-md px-2.5 py-1 font-medium cursor-pointer transition-colors " +
                  (lineMetric === "unitPrice"
                    ? "bg-quota-agy-soft text-quota-agy-text"
                    : "text-quota-secondary hover:text-quota-primary")
                }
              >
                综合均价 /M
              </button>
            </div>
          )}
        </div>

        {/* Trend Chart */}
        <div className="h-60">
          {data.length === 0 ? <EmptyChart text="首周建档中，等待有效周额度快照" /> : (
            <ResponsiveContainer width="100%" height="100%">
              <ComposedChart data={data}>
                <CartesianGrid strokeDasharray="3 3" stroke={gridColor} />
                <XAxis dataKey="label" tick={axisTick} />
                {hasCost && <YAxis yAxisId="cost" tick={axisTick} tickFormatter={money.label} />}
                <YAxis yAxisId="pct" orientation="right" domain={[0, 100]} tick={axisTick} tickFormatter={(value) => value + "%"} />
                {lineMetric === "tokens" && hasCapacity && (
                  <YAxis yAxisId="rightMetric" orientation="right" tick={axisTick} tickFormatter={(value) => formatTokens(value)} />
                )}
                {lineMetric === "unitPrice" && hasUnitPrice && (
                  <YAxis
                    yAxisId="rightMetric"
                    orientation="right"
                    tick={axisTick}
                    tickFormatter={(value) => (currency === "cny" ? "¥" : "$") + Number(value).toFixed(2)}
                  />
                )}
                <Tooltip
                  cursor={{ fill: "var(--bg-surface)" }}
                  content={<WeeklyCycleTooltip currency={currency} fx={fx} />}
                />
                <Legend wrapperStyle={legendStyle} />
                {hasCost && baselineLine !== null && (
                  <ReferenceLine
                    yAxisId="cost"
                    y={baselineLine}
                    stroke="var(--chart-axis)"
                    strokeDasharray="4 4"
                    ifOverflow="extendDomain"
                    label={{ value: `同套餐近${baselineSampleCount}周基线`, position: "insideBottomLeft", fill: "var(--chart-axis)", fontSize: 11 }}
                  />
                )}
                {hasCost && <Bar yAxisId="cost" dataKey="fullWeekCost" name="反推 100% 估值" maxBarSize={48} radius={[6, 6, 0, 0]} fill="var(--chart-bar-agy)" isAnimationActive={false} />}
                <Line yAxisId="pct" dataKey="cacheHitRatePct" name="缓存命中率" stroke="var(--chart-bar-cdx)" dot={showDot} isAnimationActive={false} />
                {lineMetric === "tokens" && hasCapacity && (
                  <Line yAxisId="rightMetric" dataKey="chartFullWeekTokens" name={tokenLineLabel}
                    stroke="var(--chart-line-tokens)" strokeDasharray="5 3" dot={showDot} connectNulls isAnimationActive={false} />
                )}
                {lineMetric === "unitPrice" && hasUnitPrice && (
                  <Line yAxisId="rightMetric" dataKey="unitPriceChart" name={`综合均价 (${money.unit}/M)`}
                    stroke="var(--chart-line-tokens)" strokeDasharray="5 3" dot={showDot} isAnimationActive={false} />
                )}
              </ComposedChart>
            </ResponsiveContainer>
          )}
        </div>
      </div>

      {/* Historical Weekly Cycles Detail Table */}
      <div className="space-y-2">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h3 className="text-sm font-semibold text-quota-primary">历史周期明细</h3>
          <span className="text-xs text-quota-muted">
            点击任意行展开模型占比与输入/输出明细 · 反推值 = 已用值 ÷ 已用额度%
          </span>
        </div>
        <div className="max-h-96 overflow-auto rounded-lg border border-quota-inner">
          <table className="w-full whitespace-nowrap text-left text-[13px] num-tabular">
            <thead className="sticky top-0 z-10 bg-quota-elevated text-xs text-quota-secondary">
              <tr>
                <th className="px-2.5 py-2">历史周期 / 主模型</th>
                <th className="px-2 py-2 text-right">已用额度</th>
                <th className="px-2 py-2 text-right">等价估值</th>
                <th className="px-2 py-2 text-right">反推 100% 估值</th>
                <th className="px-2 py-2 text-right">已用 Token / 均价</th>
                <th className="px-2 py-2 text-right">反推满周总 Token</th>
                <th className="px-2.5 py-2 text-right">缓存率</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-quota-border">
              {tableRows.map((row) => {
                const rowKey = `${row.cycleStartMs}-${row.planTier ?? ""}`;
                const expanded = expandedCycle === rowKey;
                const canCompareBaseline =
                  row.isCurrentPlan !== false &&
                  chart.baseline4wUsd !== null &&
                  chart.baseline4wUsd > 1e-6 &&
                  row.inferredFullWeekUsd !== null &&
                  row.maxUsedPercent >= 10 &&
                  (row.isCurrent || baselineSampleCount >= 2);
                const fullWeekDelta = canCompareBaseline
                  ? ((row.inferredFullWeekUsd! - chart.baseline4wUsd!) / chart.baseline4wUsd!) * 100
                  : null;
                const outputTokens = row.usedOutputTokens ?? (row.hasTotalTokens
                  ? Math.max(0, row.usedTokens - row.usedInputTokens)
                  : null);
                const tokenTitle = outputTokens !== null
                  ? `总计 ${formatTokens(row.usedTokens, false)}（输入 ${formatTokens(row.usedInputTokens)} · 输出 ${formatTokens(outputTokens)}）`
                  : `早期归档仅含输入 Token：${formatTokens(row.usedInputTokens, false)}`;
                const fullTokenTitle = row.inferredFullWeekInputTokens !== null
                  ? `满周输入约 ${formatTokens(row.inferredFullWeekInputTokens)}`
                  : "已用额度不足 1%，暂不反推";
                const deltaTitle = fullWeekDelta !== null && chart.baseline4wUsd !== null
                  ? `较近${baselineSampleCount}周基线 ${formatMoney(chart.baseline4wUsd, chart.baseline4wCny, currency)} 的涨跌幅`
                  : undefined;

                return (
                  <Fragment key={rowKey}>
                    <tr
                      className={"hover:bg-quota-surface " + (row.isCurrent ? "bg-quota-surface/50" : "")}
                    >
                      <td className="px-2.5 py-2" title={formatFullCycleRange(row.cycleStartMs, row.cycleEndMs)}>
                        <button
                          type="button"
                          aria-expanded={expanded}
                          onClick={() => setExpandedCycle(expanded ? "" : rowKey)}
                          className="group flex flex-col items-start text-left cursor-pointer"
                        >
                          <div className="flex items-center gap-1">
                            <ChevronDown
                              aria-hidden
                              className={"h-3.5 w-3.5 text-quota-muted transition-transform " + (expanded ? "rotate-180 text-quota-agy" : "-rotate-90 group-hover:text-quota-primary")}
                            />
                            <span className="text-quota-primary group-hover:underline">
                              {formatCycleShortRange(row.cycleStartMs, row.cycleEndMs)}
                            </span>
                            {row.planTier && (
                              <span className="text-[11px] uppercase text-quota-secondary">{row.planTier}</span>
                            )}
                            {row.isCurrent && (
                              <span className="ml-1 rounded-md bg-quota-agy-soft px-1.5 py-0.5 font-sans text-[11px] font-medium text-quota-agy-text">
                                进行中
                              </span>
                            )}
                            {row.windowMode === "rolling" && (
                              <span className="ml-0.5 rounded-md border border-quota-inner px-1 py-0.5 font-sans text-[11px] text-quota-muted">
                                滚动
                              </span>
                            )}
                            {row.isEarlyReset && (
                              <span className="ml-0.5 rounded-md border border-quota-inner px-1 py-0.5 font-sans text-[11px] text-quota-muted">
                                提前重置
                              </span>
                            )}
                          </div>
                          {row.modelSummary && (
                            <span
                              className="mt-0.5 max-w-52 truncate pl-4.5 font-sans text-[11px] text-quota-secondary"
                              title={row.modelSummary}
                            >
                              {row.modelSummary}
                            </span>
                          )}
                        </button>
                      </td>
                      <td className="px-2 py-2 text-right align-top">
                        <div className="inline-flex items-center justify-end gap-1.5">
                          <div className="h-1.5 w-10 overflow-hidden rounded-full bg-quota-track">
                            <div
                              className={"h-full rounded-full " + barFill}
                              style={{ width: `${Math.min(100, Math.max(2, row.maxUsedPercent))}%` }}
                            />
                          </div>
                          <span className="w-11 font-medium text-quota-primary">
                            {row.maxUsedPercent.toFixed(1)}%
                          </span>
                        </div>
                        {row.requests != null && (
                          <div className="mt-0.5 text-[11px] text-quota-muted">
                            {formatTokens(row.requests, false)} 次
                          </div>
                        )}
                      </td>
                      <td className="px-2 py-2 text-right align-top text-quota-primary">
                        {formatMoney(row.usedCostUsd, row.usedCostUsd * fx, currency)}
                      </td>
                      <td
                        className="px-2 py-2 text-right align-top"
                        title={row.maxUsedPercent < 10 ? "本周期已用不足 10%，反推满周估值波动较大" : deltaTitle}
                      >
                        <span className="font-semibold text-quota-primary">
                          {row.inferredFullWeekUsd !== null
                            ? formatMoney(row.inferredFullWeekUsd, row.inferredFullWeekUsd * fx, currency)
                            : "待校准"}
                        </span>
                        {fullWeekDelta !== null && (
                          <span
                            className={
                              "ml-1 text-xs " +
                              (fullWeekDelta <= -15
                                ? "text-quota-danger"
                                : fullWeekDelta >= 15
                                  ? "text-quota-good"
                                  : "text-quota-muted")
                            }
                          >
                            {formatSignedPct(fullWeekDelta)}
                          </span>
                        )}
                      </td>
                      <td className="px-2 py-2 text-right align-top" title={tokenTitle}>
                        <div className="text-quota-primary">
                          {formatTokens(row.usedTokens)}
                          {!row.hasTotalTokens && (
                            <span className="ml-1 font-sans text-[11px] text-quota-muted">仅入</span>
                          )}
                        </div>
                        {row.unitPriceUsdPerM !== null && (
                          <div
                            className={
                              "mt-0.5 text-[11px] " +
                              (row.isHighUnitPrice ? "font-medium text-quota-warn" : "text-quota-muted")
                            }
                            title={row.isHighUnitPrice ? "本周期模型综合单价偏高（高单价模型会拉低满周 Token 数，不代表降额）" : "每百万 Token 综合单价"}
                          >
                            均 {formatUnitPrice(row.unitPriceUsdPerM, fx, currency)}
                          </div>
                        )}
                      </td>
                      <td className="px-2 py-2 text-right align-top font-medium text-quota-info" title={fullTokenTitle}>
                        {row.inferredFullWeekTokens !== null ? formatTokens(row.inferredFullWeekTokens) : "待校准"}
                        {row.inferredFullWeekTokens !== null && !row.hasInferredTotalTokens && (
                          <span className="ml-1 font-sans text-[11px] font-normal text-quota-muted">仅入</span>
                        )}
                      </td>
                      <td className="px-2.5 py-2 text-right align-top font-medium text-quota-good">
                        {row.cacheHitRatePct.toFixed(1)}%
                      </td>
                    </tr>
                    {expanded && (
                      <tr>
                        <td colSpan={7} className="px-2.5 py-2">
                          <CycleDetailDrawer row={row} fx={fx} currency={currency} />
                        </td>
                      </tr>
                    )}
                  </Fragment>
                );
              })}
              {tableRows.length === 0 && (
                <tr>
                  <td colSpan={7} className="p-5 text-center font-sans text-quota-secondary">
                    暂无已归档的周额度周期（需至少 1 条带有效周额度消耗的快照）
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </div>
    </section>
  );
}

function TpsTimeline({ provider }: { provider: ProviderView }) {
  const [selectedModel, setSelectedModel] = useState("");
  const [selectedTier, setSelectedTier] = useState<ServiceTier | null>(null);
  const series = provider.tpsByModelTier;
  const models = [...new Set(series.map((view) => view.primaryModel))];
  const preferred = provider.antiThrottle.primaryModel;
  const model = models.includes(selectedModel) ? selectedModel : models.includes(preferred) ? preferred : models[0];
  const matching = series.filter((view) => view.primaryModel === model);
  const timeline = matching.find((view) => view.serviceTier === selectedTier)
    ?? matching.find((view) => view.serviceTier === provider.antiThrottle.serviceTier)
    ?? matching[0] ?? provider.antiThrottle;
  const { baseline7dP50Tps: p50, baseline7dP90Tps: p90 } = timeline;
  const status = throttleBadge(timeline.status);
  const data = useMemo(() => timeline.history7dSamples.map((point, index, samples) => {
    const window = samples.slice(Math.max(0, index - 4), index + 1);
    const seconds = window.reduce((total, sample) => total + sample.durationSecs, 0);
    const tokens = window.reduce((total, sample) => total + sample.outputTokens, 0);
    return { ...point, movingMean: seconds > 0 ? tokens / seconds : null };
  }), [timeline.history7dSamples]);
  return (
    <section className="glass-card rounded-xl p-5">
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-base font-semibold text-quota-primary">近 7 天输出 TPS</h2>
        {models.length > 0 && (
          <div className="flex min-w-0 flex-wrap items-center gap-2.5">
            <label className="text-[13px] text-quota-secondary">模型{" "}
              <select aria-label="TPS 模型" className={selectClass + " max-w-56"} value={timeline.primaryModel}
                onChange={(event) => { setSelectedModel(event.target.value); setSelectedTier(null); }}>
                {models.map((id) => <option value={id} key={id}>{id}</option>)}
              </select>
            </label>
            <label className="text-[13px] text-quota-secondary">档位{" "}
              <select aria-label="TPS 档位" className={selectClass} value={timeline.serviceTier}
                onChange={(event) => setSelectedTier(event.target.value as ServiceTier)}>
                {matching.map((view) => <option value={view.serviceTier} key={view.serviceTier}>{view.serviceTier}</option>)}
              </select>
            </label>
          </div>
        )}
      </div>
      <div className="mb-3 flex items-center gap-3 text-[13px] num-tabular text-quota-secondary">
        <span className={"rounded-md border px-2 py-0.5 text-xs " + status.className}>{status.label}</span>
        <span>P50 {p50?.toFixed(1) ?? "—"} · P90 {p90?.toFixed(1) ?? "—"} t/s</span>
      </div>
      <div className="h-64">
        {data.length === 0 ? <EmptyChart text="这个模型档位近 7 天暂无有效计时样本" /> : (
          <ResponsiveContainer width="100%" height="100%">
            <ComposedChart data={data}>
              <CartesianGrid strokeDasharray="3 3" stroke={gridColor} />
              <XAxis dataKey="timestampMs" type="number" scale="time" tick={axisTick}
                domain={data[0].timestampMs === data.at(-1)?.timestampMs
                  ? [data[0].timestampMs - 60_000, data[0].timestampMs + 60_000] : ["dataMin", "dataMax"]}
                tickFormatter={(time: number) => new Date(time).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })} />
              <YAxis tick={axisTick} />
              <Tooltip
                contentStyle={tooltipStyle}
                itemStyle={tooltipItemStyle}
                labelStyle={tooltipLabelStyle}
                formatter={(value) => Number(value).toFixed(1) + " t/s"}
                labelFormatter={(time) => new Date(Number(time)).toLocaleString("zh-CN", { hour12: false })}
              />
              <Legend wrapperStyle={legendStyle} />
              {p50 !== null && p90 !== null && (p50 === p90
                ? <ReferenceLine y={p50} stroke="var(--chart-axis)" strokeDasharray="4 4" ifOverflow="extendDomain" />
                : <ReferenceArea y1={p50} y2={p90} fill="var(--chart-bar-agy)" fillOpacity={0.16} ifOverflow="extendDomain" />)}
              <Line dataKey="tps" name="实测 TPS" stroke="none" dot={{ r: 3, fill: "var(--chart-dot-tps)", stroke: "none" }} isAnimationActive={false} />
              <Line dataKey="movingMean" name="近 5 次加权均值" stroke="var(--chart-bar-cdx)" dot={false} isAnimationActive={false} />
            </ComposedChart>
          </ResponsiveContainer>
        )}
      </div>
    </section>
  );
}

function DailyHeatmap({ vm, provider, currency }: ChartProps & { provider: ProviderView }) {
  const days = datesEndingOn(vm.localDate, 365);
  const source = new Map(provider.daily.map((point) => [point.date, point]));
  const points = days.map((date) => source.get(date));
  const maxTokens = Math.max(1, ...points.map((point) => point?.totalTokens ?? 0));
  const offset = (new Date(dateMs(days[0])).getUTCDay() + 6) % 7;
  return (
    <section className="glass-card space-y-3 rounded-xl p-5">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-base font-semibold text-quota-primary">365 天用量热力图</h2>
        <span className="text-[13px] text-quota-secondary num-tabular">{days[0]} 至 {vm.localDate}</span>
      </div>
      <div className="overflow-x-auto">
        <div role="img" aria-label="365 天用量，按周排列，周一在第一行"
          className="grid w-full min-w-max grid-flow-col grid-rows-7 auto-cols-[minmax(9px,1fr)] gap-1">
          {Array.from({ length: offset }, (_, index) => <div key={index} aria-hidden="true" />)}
          {days.map((date, index) => {
            const point = points[index];
            const expired = date < vm.usageHistoryFrom && !point;
            const ratio = (point?.totalTokens ?? 0) / maxTokens;
            const background = expired ? "transparent"
              : ratio === 0 ? "var(--heatmap-empty)"
              : ratio > 0.75 ? "var(--heatmap-high)"
              : ratio > 0.4 ? "var(--heatmap-mid)"
              : "var(--heatmap-low)";
            const label = point ? formatTokens(point.totalTokens) + " Token · " + formatMoney(point.costUsd, point.costCny, currency)
              : expired ? "超出配置留存范围" : "无用量记录";
            return <div key={date} title={date + " · " + label}
              style={{ backgroundColor: background }}
              className={"h-3 rounded-[3px] border border-quota-border " + (expired ? "border-dashed" : "")} />;
          })}
        </div>
      </div>
      <p className="text-xs text-quota-secondary">颜色表示 Token 用量，虚线表示超出留存范围。留存边界当天可能只有部分记录。</p>
    </section>
  );
}

function WeeklyBill({ vm, provider, currency }: ChartProps & { provider: ProviderView }) {
  return (
    <section className="glass-card rounded-xl p-5">
      <h2 className="mb-3 text-base font-semibold text-quota-primary">自然周账单与环比</h2>
      <div className="max-h-80 overflow-auto">
        <table className="w-full whitespace-nowrap text-left text-sm num-tabular">
          <thead className="sticky top-0 bg-quota-elevated text-xs text-quota-secondary"><tr>
            <th className="p-2.5">本地自然周</th><th className="p-2.5 text-right">请求</th>
            <th className="p-2.5 text-right">Token</th><th className="p-2.5 text-right">等效费用</th>
            <th className="p-2.5 text-right">较上周</th>
          </tr></thead>
          <tbody className="divide-y divide-quota-border">
            {provider.weekly.slice(-54).reverse().map((week) => (
              <tr key={week.weekStart} className="hover:bg-quota-surface">
                <td className="p-2.5">{week.weekStart} 至 {week.weekEnd}
                  {week.weekEnd >= vm.localDate ? " · 进行中" : week.weekStart < vm.usageHistoryFrom ? " · 留存边界" : ""}
                </td>
                <td className="p-2.5 text-right">{week.requests || "无记录"}</td>
                <td className="p-2.5 text-right">{formatTokens(week.totalTokens)}</td>
                <td className="p-2.5 text-right">{formatMoney(week.costUsd, week.costCny, currency)}</td>
                <td className="p-2.5 text-right">{formatSignedPct(week.wowCostDeltaPct)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

function EmptyChart({ text }: { text: string }) {
  return <div className="flex h-full items-center justify-center rounded-lg border border-dashed border-quota-border text-sm text-quota-secondary">{text}</div>;
}
