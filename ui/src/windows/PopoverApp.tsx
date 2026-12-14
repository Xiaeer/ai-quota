import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronDown, ChevronLeft, ChevronRight, ChevronUp, ExternalLink, RefreshCw } from "lucide-react";
import type { CurrencyMode, ModelBreakdownView, ProviderView, ServiceTier } from "../types/quota";
import {
  fetchDashboardSnapshot,
  focusPopover,
  forceRefresh,
  hidePopover,
  isTauriRuntime,
  openDashboard,
  resizePopover,
  setPopoverHovered,
  subscribeDashboard,
} from "../transport/client";
import { useSnapshot, useVisibleClock } from "../transport/useQuota";
import { ProviderLogo } from "../components/ProviderLogo";
import { QuotaCard } from "../components/QuotaCard";
import { Sparkline } from "../components/Sparkline";
import {
  formatCny,
  formatMoney,
  formatSignedPct,
  formatTimeClock,
  formatTokens,
  formatUsd,
  freshnessBadge,
  isOldTps,
  throttleBadge,
} from "../utils/format";

const currencies: CurrencyMode[] = ["both", "usd", "cny"];
const currencyLabels = { both: "$/¥", usd: "$", cny: "¥" };
const tierLabels: Record<ServiceTier, string> = {
  standard: "Standard", fast: "Fast", ultrafast: "Ultrafast", flex: "Flex", unknown: "Unknown",
};
const defaultTiers: ServiceTier[] = ["standard", "fast", "ultrafast"];
const actionBaseClass = "inline-flex h-7 shrink-0 items-center justify-center rounded-lg border border-quota-border bg-quota-card text-xs font-medium text-quota-primary hover:bg-quota-hover disabled:opacity-50 cursor-pointer transition-colors";
const actionClass = `${actionBaseClass} px-2.5`;

export function PopoverApp() {
  const { data: vm, apply, error, setError } = useSnapshot(fetchDashboardSnapshot, subscribeDashboard);
  const { now, visible } = useVisibleClock();
  const [refreshing, setRefreshing] = useState(false);
  const refreshingRef = useRef(false);
  const [focused, setFocused] = useState(() => (typeof document !== "undefined" ? document.hasFocus() : false));
  const [currency, setCurrency] = useState<CurrencyMode>("both");
  const dataCurrency = vm?.currency;
  const desktop = isTauriRuntime();
  const header = useRef<HTMLElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const footer = useRef<HTMLElement>(null);

  useEffect(() => {
    if (dataCurrency) setCurrency(dataCurrency);
  }, [dataCurrency]);

  const refresh = useCallback(async () => {
    if (refreshingRef.current) return;
    refreshingRef.current = true;
    setRefreshing(true);
    try {
      apply(await forceRefresh());
    } catch (err) {
      setError(String(err));
    } finally {
      refreshingRef.current = false;
      setRefreshing(false);
    }
  }, [apply, setError]);

  useEffect(() => {
    if (!visible) {
      setFocused(false);
      return;
    }
    const syncFocus = () => setFocused(document.hasFocus());
    syncFocus();
    window.addEventListener("focus", syncFocus);
    window.addEventListener("blur", syncFocus);
    return () => {
      window.removeEventListener("focus", syncFocus);
      window.removeEventListener("blur", syncFocus);
    };
  }, [visible]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.key === "Escape" || event.code === "Escape") && desktop) {
        event.preventDefault();
        void hidePopover().catch((err: unknown) => setError(String(err)));
      } else if (
        (event.key.toLowerCase() === "r" || (event.key === "Process" && event.code === "KeyR")) &&
        !event.repeat &&
        !event.ctrlKey && !event.metaKey && !event.altKey &&
        !(event.target instanceof HTMLElement && event.target.matches("input, textarea, select"))
      ) {
        event.preventDefault();
        void refresh();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [desktop, refresh, setError]);

  useEffect(() => {
    if (!desktop || !visible || !header.current || !content.current || !footer.current) return;
    const sections = [header.current, content.current, footer.current];
    let lastHeight = 0;
    const observer = new ResizeObserver(() => {
      const height = Math.min(740, Math.ceil(2 + sections.reduce((sum, part) => sum + part.getBoundingClientRect().height, 0)));
      if (Math.abs(lastHeight - height) <= 1) return;
      lastHeight = height;
      void resizePopover(height).catch((err: unknown) => setError(String(err)));
    });
    for (const section of sections) observer.observe(section);
    return () => observer.disconnect();
  }, [desktop, visible, setError]);

  const hover = (hovered: boolean) => {
    void setPopoverHovered(hovered).catch((err: unknown) => setError(String(err)));
  };

  const providers = vm?.providers.filter((provider) => provider.enabled) ?? [];
  return (
    <div
      onPointerDownCapture={(event) => {
        if (
          desktop &&
          event.isTrusted &&
          event.button === 0 &&
          !(event.target instanceof Element && event.target.closest("[data-open-dashboard]"))
        ) {
          void focusPopover().catch((err: unknown) => setError(String(err)));
        }
      }}
      onPointerEnter={(event) => {
        if (event.pointerType === "mouse" && event.buttons === 0) hover(true);
      }}
      onPointerLeave={(event) => {
        if (event.pointerType === "mouse") hover(false);
      }}
      className="glass-panel flex h-full w-full flex-col overflow-hidden rounded-xl text-quota-primary"
    >
      <header ref={header} className="grid shrink-0 grid-cols-[minmax(0,1fr)_auto] items-start gap-x-2 gap-y-1 border-b border-quota-border px-3.5 py-2">
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-1.5">
            <span className="shrink-0 text-sm font-medium text-quota-secondary" title="将各启用平台当前统计周期内记录的用量按 API 单价折算后相加">
              本周期用量估值
            </span>
            {vm && vm.combined.roiMultiplier !== null && (
              <span className="num-tabular truncate rounded-md bg-emerald-500/12 px-1.5 py-0.5 text-xs font-medium text-quota-good"
                title="近 7 天用量估值外推至 30 天，再除以月订阅费">
                回本 {vm.combined.roiMultiplier.toFixed(1)}×
              </span>
            )}
          </div>
          <div
            className="num-tabular mt-0.5 break-words leading-6"
            title={vm ? formatMoney(vm.combined.weeklyCostUsd, vm.combined.weeklyCostCny, currency) : undefined}
          >
            {vm ? (
              <MoneyDisplay
                usd={vm.combined.weeklyCostUsd}
                cny={vm.combined.weeklyCostCny}
                currency={currency}
                primaryClass="text-lg font-bold tracking-tight text-quota-primary"
                secondaryClass="text-[13px] font-medium text-quota-secondary"
              />
            ) : <span className="text-lg font-bold text-quota-muted">—</span>}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5 pt-0.5">
          <button type="button" className={actionClass} title="切换币种展示" onClick={() => {
            setCurrency((current) => currencies[(currencies.indexOf(current) + 1) % currencies.length]);
          }}>
            <span className="num-tabular">{currencyLabels[currency]}</span>
          </button>
          <button
            type="button" className={`${actionBaseClass} w-7`} title="立即刷新 (R)" aria-busy={refreshing} disabled={refreshing}
            onClick={() => void refresh()}
          >
            <RefreshCw className={refreshing ? "h-3.5 w-3.5 animate-spin" : "h-3.5 w-3.5"} />
          </button>
          {desktop && (
            <button
              type="button" data-open-dashboard="" className={actionClass + " gap-1"} title="展开完整复盘大盘"
              onClick={() => void openDashboard().catch((err: unknown) => setError(String(err)))}
            >
              大盘 <ExternalLink className="h-3 w-3" />
            </button>
          )}
        </div>
        {providers.length > 0 && (
          <dl aria-label="各平台用量估值" className="col-span-2 flex flex-wrap gap-x-3.5 gap-y-0.5 text-xs text-quota-secondary">
            {providers.map(({ provider, displayName, windows: { thisWeek } }) => (
              <div key={provider} className="flex items-center gap-1">
                <dt className="flex items-center gap-1">
                  <ProviderLogo provider={provider} size={18} />
                  {displayName}
                </dt>
                <dd className="num-tabular font-medium text-quota-primary">{formatMoney(thisWeek.totalCostUsd, thisWeek.totalCostCny, currency)}</dd>
              </div>
            ))}
          </dl>
        )}
      </header>
      <main className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
        <div ref={content} className="space-y-2 px-3 py-2">
          {!vm ? (
            <div className="grid min-h-20 place-items-center text-sm text-quota-secondary" role={error ? "alert" : "status"}>
              {error ? "读取本地快照失败" : "正在读取本地快照…"}
            </div>
          ) : providers.length === 0 ? (
            <div className="grid min-h-20 place-items-center text-sm text-quota-secondary">未启用统计平台</div>
          ) : providers.map((provider) => (
            <ProviderCard key={provider.provider} provider={provider} currency={currency} now={now} />
          ))}
        </div>
      </main>
      <footer ref={footer} className="flex shrink-0 items-center justify-between gap-2 border-t border-quota-border px-3.5 py-1.5 text-xs text-quota-secondary">
        <span className="num-tabular min-w-0 truncate" title={error ?? undefined}>
          {error ? "操作失败 · " + error
            : vm && providers.length > 0 ? "只读监听 · " + formatTimeClock(vm.generatedAtMs) : "本地只读"}
        </span>
        {desktop && (
          <span className="shrink-0 text-quota-muted">
            {focused ? "R 刷新 · Esc 关闭" : "移入窗口 · R 刷新 · Esc 关闭"}
          </span>
        )}
      </footer>
    </div>
  );
}

function MoneyDisplay({
  usd,
  cny,
  currency,
  primaryClass = "",
  secondaryClass = "text-quota-secondary font-normal",
}: {
  usd: number | null | undefined;
  cny: number | null | undefined;
  currency: CurrencyMode;
  primaryClass?: string;
  secondaryClass?: string;
}) {
  if (usd === null || usd === undefined) return <span className={primaryClass}>—</span>;
  if (currency !== "both") {
    return <span className={primaryClass}>{formatMoney(usd, cny, currency)}</span>;
  }
  return (
    <>
      <span className={primaryClass}>{formatUsd(usd)}</span>
      {" "}
      <span className={secondaryClass}>({formatCny(cny ?? usd * 7.25)})</span>
    </>
  );
}

function ProviderCard({ provider, currency, now }: { provider: ProviderView; currency: CurrencyMode; now: number }) {
  const [modelId, setModelId] = useState<string | null>(null);
  const [tier, setTier] = useState<ServiceTier | null>(null);
  const [expanded, setExpanded] = useState(false);
  const codex = provider.provider === "codex";
  const fresh = freshnessBadge(provider.freshness);
  const rolling = provider.modelsThisWeek.length === 0;
  const models = rolling ? provider.modelsRolling7d : provider.modelsThisWeek;
  const uniqueIds = [...new Set(models.map((model) => model.modelId))];
  const activeIndex = Math.max(0, uniqueIds.indexOf(modelId ?? ""));
  const modelRows = models.filter((model) => model.modelId === uniqueIds[activeIndex]);
  const shownTier = tier ?? modelRows[0]?.serviceTier ?? "standard";
  const active = codex ? modelRows.find((model) => model.serviceTier === shownTier) : modelRows[0];
  const tiers = [...new Set([
    ...defaultTiers, ...modelRows.map((row) => row.serviceTier), shownTier,
  ])];
  const capacity = provider.capacity;
  const radar = provider.antiNerf;
  const throttle = provider.antiThrottle;
  const primaryFallback = uniqueIds.length === 0;
  const lastTps = active?.stats.lastTps ?? (primaryFallback ? throttle.lastTps : null);
  const meanTps = active?.stats.avgTps ?? (primaryFallback ? throttle.cycleMeanTps : null);
  const lastAt = active?.stats.lastTpsAtMs ?? (primaryFallback ? throttle.lastTpsAtMs : null);
  const isOld = lastTps !== null && (isOldTps(lastAt, now) || (primaryFallback && throttle.lastTpsIsStale));
  const speedStatus = isOld ? "no-data" : active?.throttleStatus ?? (primaryFallback ? throttle.status : "no-data");
  const speedBadge = isOld ? { label: "旧样本", className: "border-amber-500/25 bg-amber-500/12 text-quota-warn" } : throttleBadge(speedStatus);
  const sampleCount = active?.stats.timedRequests ?? (primaryFallback ? throttle.timedSamples : 0);
  const requestCount = active?.stats.requests ?? (primaryFallback ? throttle.totalRequests : 0);
  const input = active?.stats.totalInputTokens ?? (primaryFallback ? capacity.usedInputTokens : null);
  const cacheRate = active?.stats.cacheHitRatePct ?? (primaryFallback ? capacity.cacheHitRatePct : null);
  const capacityText = capacity.inferredFullWeekInputTokens === null
    ? "待校准"
    : "满周≈" + formatTokens(capacity.inferredFullWeekInputTokens) + " · 剩≈" + formatTokens(capacity.inferredRemainingInputTokens);
  const estimateTitle = radar.inferredFullWeekUsd === null
    ? "已用 " + formatMoney(radar.usedCycleUsd, radar.usedCycleCny, currency)
    : "满周估算 " + formatMoney(radar.inferredFullWeekUsd, radar.inferredFullWeekCny, currency);
  const cacheNote = radar.cacheHitDeltaPct === null ? radar.note
    : "缓存命中率较近四周 " + (radar.cacheHitDeltaPct > 0 ? "+" : "") + radar.cacheHitDeltaPct.toFixed(1) + "pp\n" + radar.note;
  const antiNerfBadgeClass = radar.status === "tightening"
    ? "border-red-500/25 bg-red-500/12 text-quota-danger"
    : radar.status === "generous"
      ? "border-emerald-500/25 bg-emerald-500/12 text-quota-good"
      : "border-transparent bg-transparent text-quota-secondary";

  const cycleModel = (delta: number) => {
    setModelId(uniqueIds[(activeIndex + delta + uniqueIds.length) % uniqueIds.length]);
  };

  return (
    <section
      className="glass-card space-y-1.5 rounded-xl p-2.5"
      aria-label={provider.displayName}
    >
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5 text-sm">
          <ProviderLogo provider={provider.provider} size={22} />
          <span className="shrink-0 font-semibold text-quota-primary">{provider.displayName}</span>
          {provider.planTier && (
            <span className="min-w-0 truncate rounded-md border border-quota-inner bg-quota-surface px-1.5 py-0.5 text-[11px] font-medium uppercase leading-none text-quota-secondary" title={provider.planTier}>
              {provider.planTier}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <span className={"text-xs font-medium " + fresh.color}>{fresh.label}</span>
          <button
            type="button"
            className="inline-flex items-center gap-0.5 rounded-md px-1.5 py-0.5 text-xs text-quota-secondary hover:bg-quota-surface hover:text-quota-primary cursor-pointer transition-colors"
            aria-expanded={expanded}
            onClick={() => setExpanded((value) => !value)}
          >
            <span>{expanded ? "收起" : "明细"}</span>
            {expanded ? <ChevronUp className="h-3 w-3" /> : <ChevronDown className="h-3 w-3" />}
          </button>
        </div>
      </div>

      <div className={provider.weeklyQuotaOnly ? "grid grid-cols-1" : "grid grid-cols-2 gap-2"}>
        {!provider.weeklyQuotaOnly && (
          <QuotaCard title="5 小时额度" card={provider.fiveHourQuota} now={now} showForecast />
        )}
        <QuotaCard title="周额度" card={provider.weeklyQuota} now={now} showForecast />
      </div>

      <div className="flex min-w-0 items-center gap-1.5 px-0.5 text-[13px]">
        <span className="shrink-0 text-xs text-quota-secondary">模型</span>
        <span className="min-w-0 flex-1 truncate font-medium text-quota-primary" title={modelRows[0]?.displayName ?? throttle.primaryModel}>
          {modelRows[0]?.displayName ?? (throttle.primaryModel || "暂无记录")}
        </span>
        {uniqueIds.length > 1 && (
          <div className="flex shrink-0 items-center gap-0.5 text-quota-secondary">
            <button type="button" className="rounded-md p-0.5 hover:bg-quota-surface hover:text-quota-primary cursor-pointer" onClick={() => cycleModel(-1)} title="上一个模型">
              <ChevronLeft className="h-3.5 w-3.5" />
            </button>
            <span className="num-tabular text-[11px]">{activeIndex + 1}/{uniqueIds.length}</span>
            <button type="button" className="rounded-md p-0.5 hover:bg-quota-surface hover:text-quota-primary cursor-pointer" onClick={() => cycleModel(1)} title="下一个模型">
              <ChevronRight className="h-3.5 w-3.5" />
            </button>
          </div>
        )}
        {codex && modelRows.length > 0 && (
          <select
            aria-label="Codex 服务档位" value={shownTier} className="shrink-0 rounded-lg border border-quota-border bg-quota-select px-2 py-0.5 text-xs text-quota-primary"
            onChange={(event) => setTier(event.target.value as ServiceTier)}
          >
            {tiers.map((item) => <option key={item} value={item}>{tierLabels[item]}</option>)}
          </select>
        )}
      </div>

      <div className="divide-y divide-quota-inner rounded-lg border border-quota-inner bg-quota-surface px-2.5">
        <DecisionRow label="容量">
          <div className="num-tabular flex min-w-0 flex-col items-end text-right leading-4">
            <span className="font-medium text-quota-info" title={capacity.note}>
              平台 {capacityText}
            </span>
            <span className="text-[11px] text-quota-secondary">
              {primaryFallback ? "平台输入" : rolling ? "近7日输入" : "本周输入"} {formatTokens(input)} · 缓存 {cacheRate === null ? "—" : cacheRate.toFixed(1) + "%"}
            </span>
          </div>
        </DecisionRow>
        <DecisionRow label="防降额">
          <div className="num-tabular flex min-w-0 flex-wrap items-center justify-end gap-x-1.5 gap-y-0.5 text-right">
            <span className="break-all" title={estimateTitle}>
              <span className="text-quota-secondary">{radar.inferredFullWeekUsd === null ? "已用 " : "满周估算 "}</span>
              <MoneyDisplay
                usd={radar.inferredFullWeekUsd ?? radar.usedCycleUsd}
                cny={radar.inferredFullWeekUsd === null ? radar.usedCycleCny : radar.inferredFullWeekCny}
                currency={currency}
                primaryClass="font-semibold text-quota-primary"
                secondaryClass="text-quota-secondary"
              />
            </span>
            <span
              className={"shrink-0 rounded-md border px-1.5 text-[11px] " + antiNerfBadgeClass}
              title={cacheNote}
            >
              {radar.deltaVsBaselinePct === null ? "基线建档中" : "近4周 " + formatSignedPct(radar.deltaVsBaselinePct)}
            </span>
          </div>
        </DecisionRow>
        <DecisionRow label="防限速">
          <div className="flex min-w-0 flex-wrap items-center justify-end gap-x-1.5 gap-y-0.5">
            <div className="num-tabular text-right leading-4">
              <span className="font-semibold text-quota-primary">{formatTps(lastTps)}</span>
              <span className="text-[11px] text-quota-secondary"> / 均 {formatTps(meanTps)} t/s</span>
              <span className="ml-1 text-[11px] text-quota-muted">({sampleCount}/{requestCount})</span>
            </div>
            <Sparkline
              samples={active?.recentSparkline ?? (primaryFallback ? throttle.recentSparkline : [])}
              baselineTps={active?.baseline7dTps ?? (primaryFallback ? throttle.baseline7dTps : null)}
              status={speedStatus}
              width={52}
              height={16}
            />
            <span className={"shrink-0 rounded-md border px-1.5 text-[11px] font-medium " + speedBadge.className}>{speedBadge.label}</span>
          </div>
        </DecisionRow>
      </div>

      {expanded && <Details provider={provider} active={active} models={models} />}
    </section>
  );
}

function DecisionRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 items-center justify-between gap-2 py-1.5 text-xs">
      <span className="w-10 shrink-0 font-medium text-quota-secondary">{label}</span>
      {children}
    </div>
  );
}

function formatTps(value: number | null): string {
  if (value === null) return "—";
  return value >= 1_000 ? formatTokens(value) : value.toFixed(1);
}

function Details({ provider, active, models }: {
  provider: ProviderView;
  active: ModelBreakdownView | undefined;
  models: ModelBreakdownView[];
}) {
  const stats = active?.stats;
  const otherModels = models.filter((model) => model !== active);
  const sourceRequests = provider.sources.reduce((sum, row) => sum + row.requests, 0);
  const breakdown = stats ? [
    ["总输入", stats.totalInputTokens, stats.tokenCosts.inputUsd],
    ["缓存命中", stats.cacheReadTokens, stats.tokenCosts.cachedInputUsd],
    ["未缓存输入", stats.uncachedInputTokens, stats.tokenCosts.uncachedInputUsd],
    ["缓存写入", stats.cacheWriteTokens, stats.tokenCosts.cacheWriteInputUsd],
    ["输出", stats.outputTokens, stats.tokenCosts.outputUsd],
  ] as const : [];
  return (
    <div className="space-y-1.5 border-t border-quota-border pt-2 text-xs">
      {stats ? (
        <dl className="num-tabular grid grid-cols-2 gap-x-2 gap-y-1">
          {breakdown.map(([label, count, cost]) => (
            <div key={label} className="flex min-w-0 justify-between gap-1">
              <dt className="shrink-0 text-quota-secondary">{label}</dt>
              <dd className="break-all text-right">{formatTokens(count)} ({formatUsd(cost)})</dd>
            </div>
          ))}
          <div className="flex min-w-0 justify-between gap-1">
            <dt className="shrink-0 text-quota-secondary">
              {provider.provider === "codex" ? "其中推理" : "缓存节省"}
            </dt>
            <dd className="break-all text-right">
              {provider.provider === "codex"
                ? formatTokens(stats.reasoningTokens) + " (" + formatUsd(stats.tokenCosts.reasoningOutputUsd) + ")"
                : formatUsd(stats.cacheSavingsUsd)}
            </dd>
          </div>
        </dl>
      ) : <div className="text-quota-secondary">当前选择暂无模型请求记录</div>}
      <div className="num-tabular text-quota-secondary">
        {stats ? "所选模型" : "平台本周"}价格覆盖率 {(stats?.coveragePercent ?? provider.windows.thisWeek.coveragePercent).toFixed(1)}%
      </div>
      {otherModels.length > 0 && (
        <ul className="space-y-0.5 border-t border-quota-border pt-1">
          {otherModels.map((model) => (
            <li key={model.modelId + "/" + model.serviceTier} className="flex items-center justify-between gap-1">
              <span className="min-w-0 truncate" title={model.displayName}>{model.displayName} · {tierLabels[model.serviceTier]}</span>
              <span className="num-tabular shrink-0 text-quota-secondary">{formatTokens(model.stats.totalTokens)} · {formatUsd(model.stats.totalCostUsd)}</span>
            </li>
          ))}
        </ul>
      )}
      {provider.secondaryBuckets.length > 0 && (
        <ul className="num-tabular space-y-0.5 border-t border-quota-border pt-1">
          {provider.secondaryBuckets.map((bucket) => (
            <li key={bucket.bucketId + "/" + bucket.windowKind} className="flex items-center justify-between gap-1">
              <span className="min-w-0 truncate" title={bucket.label}>{bucket.label} · {bucket.windowKind === "weekly" ? "周" : bucket.windowKind === "five_hour" ? "5h" : "额度"}</span>
              <span className="shrink-0 text-quota-secondary">
                {bucket.disabled ? "未启用" : (bucket.remainingPercent === null ? "—" : bucket.remainingPercent.toFixed(1) + "%") + " · " + freshnessBadge(bucket.freshness).label}
              </span>
            </li>
          ))}
        </ul>
      )}
      {provider.sources.length > 0 && (
        <div className="num-tabular space-y-0.5 border-t border-quota-border pt-1 text-quota-secondary">
          <div>来源请求占比</div>
          {provider.sources.map((source) => (
            <div key={source.source}>
              {source.source.toUpperCase()} {sourceRequests > 0 ? (source.requests / sourceRequests * 100).toFixed(1) + "%" : "—"} · {source.requests} 次 · {formatUsd(source.costUsd)}
            </div>
          ))}
        </div>
      )}
      {provider.diagnostics.warnings.map((warning, index) => (
        <div key={index} className="break-all rounded-md bg-amber-500/10 px-1.5 py-0.5 text-quota-warn">{warning}</div>
      ))}
    </div>
  );
}
