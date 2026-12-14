import { Fragment, useEffect, useMemo, useState } from "react";
import {
  BarChart3,
  ChevronDown,
  Layers,
  Moon,
  RefreshCw,
  Settings,
  ShieldCheck,
  Sun,
  TrendingDown,
} from "lucide-react";
import type {
  AppConfig,
  CurrencyMode,
  ModelBreakdownView,
  ProviderId,
  ProviderView,
  ResolvedTheme,
  ThemePreference,
} from "../types/quota";
import {
  fetchDashboardSnapshot,
  forceRefresh,
  getConfig,
  isTauriRuntime,
  saveConfig,
  subscribeDashboard,
} from "../transport/client";
import { useSnapshot } from "../transport/useQuota";
import { DashboardSettings } from "./DashboardSettings";
import { ProviderLogo } from "../components/ProviderLogo";
import { QuotaCard } from "../components/QuotaCard";
import { Sparkline } from "../components/Sparkline";
import { ProviderAnalytics, SpendingTrend } from "../components/DashboardAnalytics";
import { SessionRequestDetails } from "../components/SessionRequestDetails";
import {
  formatMoney,
  formatSignedPct,
  formatTimeClock,
  formatTokens,
  pricingFields,
} from "../utils/format";

const appIcon = new URL("../assets/ai-quota.png", import.meta.url).href;

type NavTab = "overview" | "radar" | "providers" | "settings";
type SessionOrder = "cost" | "tokens" | "time";

export function DashboardApp({
  resolvedTheme,
  browserTheme,
  onBrowserThemeChange,
}: {
  resolvedTheme: ResolvedTheme;
  browserTheme: ThemePreference;
  onBrowserThemeChange: (theme: ThemePreference) => void;
}) {
  const isDesktop = isTauriRuntime();
  const [tab, setTab] = useState<NavTab>("overview");
  const { data: vm, apply: setVm, error: snapshotError, refresh } = useSnapshot(fetchDashboardSnapshot, subscribeDashboard);
  const [currency, setCurrency] = useState<CurrencyMode>("both");
  const [refreshing, setRefreshing] = useState(false);
  const [savingTheme, setSavingTheme] = useState(false);

  // Analytics & detail filters
  const [selectedProvider, setSelectedProvider] = useState<ProviderId>("antigravity");
  const [sessionSearch, setSessionSearch] = useState("");
  const [sessionOrder, setSessionOrder] = useState<SessionOrder>("cost");
  const [expandedSession, setExpandedSession] = useState("");
  const [expandedModel, setExpandedModel] = useState("");

  const [notice, setNotice] = useState<{ text: string; error?: boolean } | null>(null);
  const [settingsRefreshCount, setSettingsRefreshCount] = useState(0);

  const configuredCurrency = vm?.currency;
  useEffect(() => {
    if (configuredCurrency) setCurrency(configuredCurrency);
  }, [configuredCurrency]);

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      await refresh(forceRefresh);
      setSettingsRefreshCount((count) => count + 1);
    } finally {
      setRefreshing(false);
    }
  };

  const handleToggleTheme = async () => {
    if (savingTheme) return;
    const next = resolvedTheme === "dark" ? "light" : "dark";
    setSavingTheme(true);
    try {
      const current = await getConfig();
      const updated: AppConfig = {
        ...current,
        desktop: { ...current.desktop, theme: next },
      };
      const nextVm = await saveConfig(current, updated);
      setVm(nextVm);
    } catch (err) {
      setNotice({ text: `切换主题失败: ${String(err)}`, error: true });
    } finally {
      setSavingTheme(false);
    }
  };

  const enabledProviders = useMemo(() => vm?.providers.filter((provider) => provider.enabled) ?? [], [vm]);
  const activeProviderView = enabledProviders.find((provider) => provider.provider === selectedProvider) ?? enabledProviders[0];

  const filteredSessions = useMemo(() => {
    if (!activeProviderView) return [];
    const rankings = {
      cost: activeProviderView.sessions,
      tokens: activeProviderView.sessionsByTokens,
      time: activeProviderView.sessionsByTime,
    };
    const list = rankings[sessionOrder];
    const q = sessionSearch.trim().toLowerCase();
    if (!q) return list;
    const matches = (row: (typeof list)[number]) =>
      row.sessionId.toLowerCase().includes(q)
      || (row.title ?? "").toLowerCase().includes(q)
      || row.primaryModel.toLowerCase().includes(q);
    const shortlist = new Map([...list, ...Object.values(rankings).flat()]
      .filter(matches).map((row) => [row.sessionId, row]));
    const orderValue = sessionOrder === "cost" ? "costUsd" : sessionOrder === "tokens" ? "totalTokens" : "lastAtMs";
    return [...shortlist.values()].sort((a, b) =>
      b[orderValue] - a[orderValue] || b.lastAtMs - a.lastAtMs || a.sessionId.localeCompare(b.sessionId),
    );
  }, [activeProviderView, sessionOrder, sessionSearch]);

  return (
    <div className="flex h-full w-full flex-col bg-quota-app text-quota-primary md:flex-row">
      <aside className="flex shrink-0 flex-col border-b border-quota-border bg-quota-sidebar p-3 md:w-60 md:justify-between md:border-r md:border-b-0 md:p-4">
        <div>
          <div className="flex items-center gap-3 px-2 pb-2 md:pb-5">
            <img className="h-9 w-9 shrink-0" src={appIcon} alt="" draggable={false} />
            <div>
              <div className="text-base font-semibold tracking-tight text-quota-primary">AI Quota</div>
              <div className="text-xs text-quota-secondary">本地只读 Token 监控</div>
            </div>
          </div>

          <nav className="grid grid-cols-2 gap-1 sm:grid-cols-4 md:grid-cols-1">
            <NavButton
              active={tab === "overview"}
              onClick={() => setTab("overview")}
              icon={<BarChart3 className="h-4 w-4" />}
              label="总览 Overview"
            />
            <NavButton
              active={tab === "radar"}
              onClick={() => setTab("radar")}
              icon={<TrendingDown className="h-4 w-4" />}
              label="防降额 & 防限速"
            />
            <NavButton
              active={tab === "providers"}
              onClick={() => setTab("providers")}
              icon={<Layers className="h-4 w-4" />}
              label="平台与会话明细"
            />
            <NavButton
              active={tab === "settings"}
              onClick={() => setTab("settings")}
              icon={<Settings className="h-4 w-4" />}
              label="价格表与设置"
            />
          </nav>
        </div>

        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-quota-border pt-2 text-xs text-quota-secondary md:mt-0 md:block md:space-y-2 md:pt-3">
          <div className="flex items-center gap-1.5 text-quota-good">
            <ShieldCheck className="h-4 w-4 shrink-0" />
            <span>100% 本地只读零风控</span>
          </div>
          {!isDesktop && (
            <div className="rounded-md border border-sky-500/25 bg-sky-500/10 px-2.5 py-1.5 text-xs text-quota-info">
              浏览器只读模式 (127.0.0.1)
            </div>
          )}
          <div className="num-tabular flex flex-wrap gap-x-2 text-xs leading-5 text-quota-muted md:block">
            <span className="md:block">价格表版本：{vm?.catalogDate ?? "—"}</span>
            <span>更新：{vm ? formatTimeClock(vm.generatedAtMs) : "--:--:--"}</span>
          </div>
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {/* Top Action Bar */}
        <header className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-quota-border bg-quota-sidebar px-4 py-3 md:px-6 md:py-3.5">
          <div className="min-w-0 max-w-full break-words">
            <h1 className="text-lg font-semibold text-quota-primary">
              {tab === "overview" && "双平台总览仪表盘"}
              {tab === "radar" && "防降额雷达 & 防限速监控"}
              {tab === "providers" && "平台窗口、模型与会话明细"}
              {tab === "settings" && "价格表管理与系统设置"}
            </h1>
            {vm?.pricingWarning && (
              <p role="status" className="mt-0.5 max-w-xl text-xs text-quota-warn">{vm.pricingWarning}</p>
            )}
            {notice && (
              <p role={notice.error ? "alert" : "status"} className={`mt-0.5 max-w-xl text-xs ${notice.error ? "text-quota-danger" : "text-quota-good"}`}>{notice.text}</p>
            )}
          </div>
          <div className="flex max-w-full flex-wrap items-center gap-2 whitespace-nowrap">
            <div className="inline-flex rounded-lg border border-quota-border bg-quota-surface p-0.5 text-[13px]">
              {(["both", "usd", "cny"] as CurrencyMode[]).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => setCurrency(m)}
                  className={`rounded-md px-2.5 py-1 text-xs font-medium cursor-pointer transition-colors ${
                    currency === m
                      ? "bg-quota-agy-soft text-quota-agy-text"
                      : "text-quota-secondary hover:text-quota-primary"
                  }`}
                >
                  {m === "both" ? "双币" : m.toUpperCase()}
                </button>
              ))}
            </div>
            {isDesktop ? (
              <button
                type="button"
                disabled={savingTheme}
                onClick={() => void handleToggleTheme()}
                title={resolvedTheme === "dark" ? "切换为浅色主题" : "切换为深色主题"}
                aria-label={resolvedTheme === "dark" ? "切换为浅色主题" : "切换为深色主题"}
                className="inline-flex items-center gap-1.5 rounded-lg border border-quota-border bg-quota-surface px-3 py-1.5 text-[13px] text-quota-primary hover:bg-quota-hover disabled:opacity-50 cursor-pointer transition-colors"
              >
                {resolvedTheme === "dark" ? <Sun className="h-4 w-4 text-quota-warn" /> : <Moon className="h-4 w-4 text-quota-agy" />}
                <span>{resolvedTheme === "dark" ? "浅色" : "深色"}</span>
              </button>
            ) : (
              <select
                aria-label="浏览器主题"
                title="浏览器主题"
                value={browserTheme}
                onChange={(event) => onBrowserThemeChange(event.currentTarget.value as ThemePreference)}
                className="cursor-pointer rounded-lg border border-quota-border bg-quota-select px-2.5 py-1.5 text-[13px] text-quota-primary"
              >
                <option value="dark">深色</option>
                <option value="light">浅色</option>
                <option value="system">跟随系统</option>
              </select>
            )}
            <button
              type="button"
              disabled={refreshing}
              onClick={() => void handleRefresh()}
              className="inline-flex items-center gap-1.5 rounded-lg border border-quota-border bg-quota-surface px-3 py-1.5 text-[13px] text-quota-primary hover:bg-quota-hover cursor-pointer transition-colors"
            >
              <RefreshCw className={`h-4 w-4 ${refreshing ? "animate-spin" : ""}`} />
              <span>立即刷新</span>
            </button>
          </div>
        </header>

        <main className="flex-1 space-y-6 overflow-y-auto p-4 md:p-6">
          {snapshotError && (
            <p role="alert" className="rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 text-sm text-quota-warn">
              {snapshotError}{vm && " · 正在显示上一次快照"}
            </p>
          )}
          {!vm && !snapshotError && tab !== "settings" && <p className="text-sm text-quota-secondary">正在读取本地用量快照…</p>}
          {/* TAB 1: OVERVIEW */}
          {tab === "overview" && vm && (
            <>
              <div className="grid grid-cols-4 gap-4">
                <KpiCard
                  label="本周双平台等效 API 价值"
                  value={formatMoney(
                    vm.combined.weeklyCostUsd,
                    vm.combined.weeklyCostCny,
                    currency,
                  )}
                  sub={`今日消耗 ${formatMoney(vm.combined.todayCostUsd, vm.combined.todayCostCny, currency)}`}
                />
                <KpiCard
                  label="折合月度价值 & 回本倍率"
                  value={
                    vm.combined.roiMultiplier !== null
                      ? `${vm.combined.roiMultiplier.toFixed(1)}×`
                      : "—"
                  }
                  sub={`预测月等值 ${formatMoney(vm.combined.monthlyProjectedUsd, vm.combined.monthlyProjectedCny, currency)} / 订阅 ${formatMoney(vm.combined.combinedSubscriptionMonthlyUsd, vm.combined.combinedSubscriptionMonthlyUsd * vm.usdToCny, currency)}`}
                  accent="text-quota-good"
                />
                <KpiCard
                  label="本周缓存节省费用"
                  value={formatMoney(
                    vm.combined.totalCacheSavingsUsd,
                    vm.combined.totalCacheSavingsCny,
                    currency,
                  )}
                  sub="Prompt Cache 命中直省"
                  accent="text-quota-info"
                />
                <KpiCard
                  label="综合缓存命中率"
                  value={`${vm.combined.overallCacheHitRatePct.toFixed(1)}%`}
                  sub="双平台本周期加权命中率"
                  accent="text-quota-agy-text"
                />
              </div>

              {/* Dual Provider Status Summary */}
              <div className="grid gap-4 sm:grid-cols-2">
                {enabledProviders.map((p) => (
                  <div key={p.provider} className="glass-card rounded-xl p-4 space-y-3">
                    <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1">
                      <div className="flex items-center gap-2">
                        <ProviderLogo provider={p.provider} size={24} />
                        <span className="font-semibold text-base text-quota-primary">{p.displayName}</span>
                        {p.planTier && (
                          <span className="rounded-md bg-quota-track px-1.5 py-0.5 text-xs uppercase text-quota-secondary">
                            {p.planTier}
                          </span>
                        )}
                      </div>
                      <span className="num-tabular text-[13px] text-quota-secondary">
                        满周估值{" "}
                        <strong className="text-quota-primary">
                          {p.antiNerf.inferredFullWeekUsd !== null
                            ? formatMoney(
                                p.antiNerf.inferredFullWeekUsd,
                                p.antiNerf.inferredFullWeekCny,
                                currency,
                              )
                            : "—"}
                        </strong>
                      </span>
                    </div>

                    <div className={p.weeklyQuotaOnly ? "grid grid-cols-1" : "grid grid-cols-2 gap-2.5"}>
                      {!p.weeklyQuotaOnly && (
                        <QuotaCard
                          title="5 小时额度"
                          card={p.fiveHourQuota}
                          showForecast={p.fiveHourQuota?.forecast.status === "estimated"}
                        />
                      )}
                      <QuotaCard
                        title="周额度"
                        card={p.weeklyQuota}
                        showForecast={p.weeklyQuota?.forecast.status === "estimated"}
                      />
                    </div>

                    <div className="grid grid-cols-3 gap-2 rounded-lg bg-quota-surface p-3 text-[13px] num-tabular">
                      <div>
                        <div className="text-xs text-quota-muted">容量摸底 (满周输入)</div>
                        <div className="mt-0.5 font-semibold text-quota-info">
                          {p.capacity.inferredFullWeekInputTokens
                            ? formatTokens(p.capacity.inferredFullWeekInputTokens)
                            : "待校准"}
                        </div>
                        <div className="text-xs text-quota-secondary">
                          缓存 {p.capacity.cacheHitRatePct.toFixed(1)}%
                        </div>
                      </div>
                      <div>
                        <div className="text-xs text-quota-muted">防降额基线</div>
                        <div className="mt-0.5 font-semibold text-quota-primary">
                          {p.antiNerf.deltaVsBaselinePct !== null
                            ? formatSignedPct(p.antiNerf.deltaVsBaselinePct)
                            : "首周建档"}
                        </div>
                        <div className="text-xs text-quota-secondary truncate" title={p.antiNerf.note}>
                          {p.antiNerf.note}
                        </div>
                      </div>
                      <div>
                        <div className="text-xs text-quota-muted">防限速 TPS</div>
                        <div className="mt-0.5 flex items-center gap-1.5">
                          <span className={`font-semibold ${p.antiThrottle.lastTpsIsStale ? "text-quota-muted" : "text-quota-good"}`}>
                            {p.antiThrottle.lastTps !== null
                              ? `${p.antiThrottle.lastTps.toFixed(1)}`
                              : "—"}
                          </span>
                          <Sparkline
                            samples={p.antiThrottle.recentSparkline}
                            baselineTps={p.antiThrottle.baseline7dTps}
                            status={p.antiThrottle.status}
                            width={52}
                            height={18}
                          />
                        </div>
                        <div className="text-xs text-quota-secondary">
                          均{" "}
                          {p.antiThrottle.cycleMeanTps !== null
                            ? `${p.antiThrottle.cycleMeanTps.toFixed(1)} t/s`
                            : "—"}
                        </div>
                      </div>
                    </div>
                  </div>
                ))}
              </div>

              <SpendingTrend vm={vm} currency={currency} />
            </>
          )}

          {tab === "radar" && vm && activeProviderView && (
            <>
              <ProviderTabs providers={enabledProviders} selected={activeProviderView.provider} onSelect={setSelectedProvider} />
              <ProviderAnalytics key={activeProviderView.provider} vm={vm} provider={activeProviderView} currency={currency} />
            </>
          )}
          {vm && enabledProviders.length === 0 && (tab === "radar" || tab === "providers") && (
            <p className="glass-card rounded-xl p-5 text-sm text-quota-secondary">当前没有启用的平台</p>
          )}

          {/* TAB 3: PROVIDER DEEP DIVE */}
          {tab === "providers" && vm && activeProviderView && (
            <>
              <ProviderTabs
                providers={enabledProviders}
                selected={activeProviderView.provider}
                onSelect={setSelectedProvider}
              />

              {/* Multi-Window Table */}
              <div className="glass-card rounded-xl p-5">
                <h2 className="mb-3 text-base font-semibold text-quota-primary">多时间窗口汇总</h2>
                <div className="overflow-x-auto">
                  <table className="w-full text-left text-sm">
                    <thead className="border-b border-quota-border text-xs text-quota-secondary">
                      <tr>
                        <th className="py-2.5">窗口</th>
                        <th className="py-2.5 text-right">请求</th>
                        <th className="py-2.5 text-right">总输入</th>
                        <th className="py-2.5 text-right">缓存命中率</th>
                        <th className="py-2.5 text-right">输出</th>
                        <th className="py-2.5 text-right">均值 TPS</th>
                        <th className="py-2.5 text-right">缓存节省</th>
                        <th className="py-2.5 text-right">等效费用</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-quota-border num-tabular">
                      {[
                        ["本 5 小时周期", activeProviderView.windows.fiveHour],
                        ["今日累计", activeProviderView.windows.today],
                        ["当前周周期", activeProviderView.windows.thisWeek],
                        ["近 7 天滚动", activeProviderView.windows.rolling7d],
                        ["账本留存全部", activeProviderView.windows.allTime],
                      ].map(([label, agg]) => {
                        const row = agg as typeof activeProviderView.windows.today;
                        return (
                          <tr key={label as string} className="hover:bg-quota-surface">
                            <td className="py-2.5 font-sans text-quota-primary">{label as string}</td>
                            <td className="py-2.5 text-right">{row.requests}</td>
                            <td className="py-2.5 text-right">
                              {formatTokens(row.totalInputTokens)}
                            </td>
                            <td className="py-2.5 text-right text-quota-good">
                              {row.cacheHitRatePct.toFixed(1)}%
                            </td>
                            <td className="py-2.5 text-right">{formatTokens(row.outputTokens)}</td>
                            <td className="py-2.5 text-right">
                              {row.avgTps !== null ? `${row.avgTps.toFixed(1)}` : "—"}
                            </td>
                            <td className="py-2.5 text-right text-quota-info">
                              {formatMoney(row.cacheSavingsUsd, row.cacheSavingsCny, currency)}
                            </td>
                            <td className="py-2.5 text-right font-semibold text-quota-primary">
                              {formatMoney(row.totalCostUsd, row.totalCostCny, currency)}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              </div>

              {/* Models Breakdown */}
              <div className="glass-card rounded-xl p-5">
                <h2 className="mb-3 text-base font-semibold text-quota-primary">本周期模型分布与单价来源</h2>
                <div className="overflow-x-auto">
                  <table className="w-full text-left text-sm">
                    <thead className="border-b border-quota-border text-xs text-quota-secondary">
                      <tr>
                        <th className="py-2.5">模型</th>
                        <th className="py-2.5">档位 / 来源</th>
                        <th className="py-2.5 text-right">请求</th>
                        <th className="py-2.5 text-right">输入 / 缓存率</th>
                        <th className="py-2.5 text-right">输出</th>
                        <th className="py-2.5 text-right">TPS (上次/均)</th>
                        <th className="py-2.5 text-right">占比</th>
                        <th className="py-2.5 text-right">等效金额</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-quota-border num-tabular">
                      {activeProviderView.modelsThisWeek.map((m) => {
                        const key = JSON.stringify([activeProviderView.provider, m.modelId, m.serviceTier]);
                        const expanded = expandedModel === key;
                        return <Fragment key={key}>
                          <tr className="hover:bg-quota-surface">
                            <td className="py-2.5 font-sans">
                              <button type="button" aria-expanded={expanded} onClick={() => setExpandedModel(expanded ? "" : key)}
                                className="max-w-52 truncate text-left font-medium text-quota-agy-text hover:underline cursor-pointer" title={m.displayName}>
                                {m.displayName}
                              </button>
                              <div className="max-w-52 truncate text-xs text-quota-muted" title={m.modelId}>{m.modelId}</div>
                            </td>
                            <td className="py-2.5 font-sans text-[13px] text-quota-secondary">
                              {m.serviceTier} · {m.pricingSource}
                            </td>
                            <td className="py-2.5 text-right">{m.stats.requests}</td>
                            <td className="py-2.5 text-right">
                              {formatTokens(m.stats.totalInputTokens)} ({m.stats.cacheHitRatePct.toFixed(1)}%)
                            </td>
                            <td className="py-2.5 text-right">{formatTokens(m.stats.outputTokens)}</td>
                            <td className="py-2.5 text-right">
                              {m.stats.lastTps?.toFixed(1) ?? "—"} / {m.stats.avgTps?.toFixed(1) ?? "—"}
                            </td>
                            <td className="py-2.5 text-right">{m.costSharePct.toFixed(1)}%</td>
                            <td className="py-2.5 text-right font-semibold text-quota-primary">
                              {formatMoney(m.stats.totalCostUsd, m.stats.totalCostCny, currency)}
                            </td>
                          </tr>
                          {expanded && <tr><td colSpan={8} className="py-2">
                            <ModelPriceDetails model={m} currency={currency} fx={vm.usdToCny} />
                          </td></tr>}
                        </Fragment>;
                      })}
                      {activeProviderView.modelsThisWeek.length === 0 && (
                        <tr><td colSpan={8} className="py-5 text-center text-quota-secondary">本周期暂无模型用量</td></tr>
                      )}
                    </tbody>
                  </table>
                </div>
              </div>

              {/* Sessions Top List */}
              <div className="glass-card rounded-xl p-5 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <h2 className="text-base font-semibold text-quota-primary">会话排行</h2>
                  <div className="flex max-w-full gap-2">
                    <select aria-label="会话排序" value={sessionOrder} onChange={(event) => setSessionOrder(event.target.value as SessionOrder)}
                      className="rounded-lg border border-quota-border bg-quota-select px-2.5 py-1.5 text-sm text-quota-primary">
                      <option value="cost">费用</option>
                      <option value="tokens">Token</option>
                      <option value="time">最近活动</option>
                    </select>
                    <input
                      type="text"
                      value={sessionSearch}
                      onChange={(e) => setSessionSearch(e.target.value)}
                      aria-label="搜索会话排行"
                      placeholder="按标题 / 模型 / 会话 ID 筛选..."
                      className="min-w-0 max-w-64 rounded-lg border border-quota-border bg-quota-input px-3 py-1.5 text-sm text-quota-primary placeholder:text-quota-muted focus:border-quota-agy focus:outline-none"
                    />
                  </div>
                </div>
                <div className="overflow-x-auto">
                  <table className="w-full text-left text-sm">
                    <thead className="border-b border-quota-border text-xs text-quota-secondary">
                      <tr>
                        <th className="py-2.5">会话</th>
                        <th className="py-2.5">来源</th>
                        <th className="py-2.5">主模型</th>
                        <th className="py-2.5">最近活动</th>
                        <th className="py-2.5 text-right">请求明细</th>
                        <th className="py-2.5 text-right">总 Token</th>
                        <th className="py-2.5 text-right">缓存率</th>
                        <th className="py-2.5 text-right">等效费用</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-quota-border num-tabular">
                      {filteredSessions.slice(0, 20).map((s, index) => {
                        const key = s.provider + ":" + s.sessionId;
                        const expanded = expandedSession === key;
                        const detailId = `session-requests-${index}`;
                        return (
                          <Fragment key={key}>
                            <tr className="hover:bg-quota-surface">
                              <td className="py-2.5 font-sans max-w-xs truncate text-quota-primary">
                                {s.title ?? s.sessionId}
                              </td>
                              <td className="py-2.5 font-sans text-quota-secondary uppercase text-xs">
                                {s.source}
                              </td>
                              <td className="max-w-36 truncate py-2.5 font-sans text-quota-secondary" title={s.primaryModel}>{s.primaryModel}</td>
                              <td className="whitespace-nowrap py-2.5">{new Date(s.lastAtMs).toLocaleString("zh-CN", { hour12: false })}</td>
                              <td className="py-2.5 text-right">
                                <button
                                  type="button"
                                  aria-expanded={expanded}
                                  aria-controls={expanded ? detailId : undefined}
                                  aria-label={`${expanded ? "收起" : "展开"}请求明细 · ${s.title ?? s.sessionId}`}
                                  onClick={() => setExpandedSession(expanded ? "" : key)}
                                  className="inline-flex items-center gap-1 whitespace-nowrap rounded-md px-1.5 py-0.5 text-quota-info hover:bg-quota-input"
                                >
                                  {formatTokens(s.requests, false)}
                                  <ChevronDown aria-hidden className={`h-3.5 w-3.5 ${expanded ? "rotate-180" : ""}`} />
                                </button>
                              </td>
                              <td className="py-2.5 text-right">{formatTokens(s.totalTokens)}</td>
                              <td className="py-2.5 text-right text-quota-good">
                                {s.cacheHitRatePct.toFixed(1)}%
                              </td>
                              <td className="py-2.5 text-right font-semibold text-quota-primary">
                                {formatMoney(s.costUsd, s.costCny, currency)}
                              </td>
                            </tr>
                            {expanded && (
                              <tr id={detailId}>
                                <td colSpan={8} className="py-2">
                                  <SessionRequestDetails
                                    key={vm.streamId}
                                    provider={s.provider}
                                    sessionId={s.sessionId}
                                    revision={vm.revision}
                                  />
                                </td>
                              </tr>
                            )}
                          </Fragment>
                        );
                      })}
                      {filteredSessions.length === 0 && (
                        <tr><td colSpan={8} className="py-5 text-center text-quota-secondary">没有匹配的会话记录</td></tr>
                      )}
                    </tbody>
                  </table>
                </div>
              </div>
            </>
          )}

          <DashboardSettings
            isDesktop={isDesktop}
            visible={tab === "settings"}
            pricingRevision={vm?.pricingRevision}
            refreshCount={settingsRefreshCount}
            agyProvider={vm?.providers.find((provider) => provider.provider === "antigravity")}
            setVm={setVm}
            notice={notice}
            setNotice={setNotice}
          />
        </main>
      </div>

    </div>
  );
}

function NavButton({
  active,
  onClick,
  icon,
  label,
}: {
  active: boolean;
  onClick: () => void;
  icon: React.ReactNode;
  label: string;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`flex w-full items-center gap-2.5 rounded-lg px-3 py-2.5 text-sm font-medium transition-colors cursor-pointer ${
        active
          ? "bg-quota-agy-soft text-quota-agy-text border border-quota-agy-border"
          : "text-quota-secondary hover:bg-quota-surface hover:text-quota-primary border border-transparent"
      }`}
    >
      {icon}
      <span>{label}</span>
    </button>
  );
}

function KpiCard({
  label,
  value,
  sub,
  accent = "text-quota-primary",
}: {
  label: string;
  value: string;
  sub: string;
  accent?: string;
}) {
  return (
    <div className="glass-card rounded-xl p-4">
      <div className="text-[13px] text-quota-secondary">{label}</div>
      <div className={`num-tabular mt-1.5 text-[22px] font-bold tracking-tight ${accent}`}>
        {value}
      </div>
      <div className="num-tabular mt-1 text-xs text-quota-muted">{sub}</div>
    </div>
  );
}

function ProviderTabs({
  providers,
  selected,
  onSelect,
}: {
  providers: ProviderView[];
  selected: ProviderId;
  onSelect: (p: ProviderId) => void;
}) {
  return (
    <div className="inline-flex rounded-xl border border-quota-border bg-quota-surface p-1 text-sm">
      {providers.map(({ provider: id, displayName }) => (
        <button
          key={id}
          type="button"
          aria-pressed={selected === id}
          onClick={() => onSelect(id)}
          className={`rounded-lg px-4 py-1.5 font-medium transition-colors cursor-pointer ${
            selected === id
              ? id === "antigravity"
                ? "bg-quota-agy-soft text-quota-agy-text"
                : "bg-quota-cdx-soft text-quota-cdx-text"
              : "text-quota-secondary hover:text-quota-primary"
          }`}
        >
          {displayName}
        </button>
      ))}
    </div>
  );
}

function ModelPriceDetails({ model, currency, fx }: { model: ModelBreakdownView; currency: CurrencyMode; fx: number }) {
  const { stats } = model;
  const costs = stats.tokenCosts;
  const buckets = [
    ["未缓存输入", stats.uncachedInputTokens, costs.uncachedInputUsd],
    ["缓存读", stats.cacheReadTokens, costs.cachedInputUsd],
    ["缓存写", stats.cacheWriteTokens, costs.cacheWriteInputUsd],
    ["输出", stats.outputTokens, costs.outputUsd],
  ] as const;
  return (
    <div className="space-y-3 rounded-lg border border-quota-border bg-quota-surface p-3.5 text-[13px]">
      <dl className="grid grid-cols-2 gap-2.5 lg:grid-cols-4">
        {buckets.map(([label, tokens, usd]) => (
          <div key={label}>
            <dt className="text-quota-secondary">{label}</dt>
            <dd className="text-quota-primary">{formatTokens(tokens)} · {formatMoney(usd, usd * fx, currency)}</dd>
          </div>
        ))}
      </dl>
      <p className="text-quota-secondary">
        其中推理 {formatTokens(stats.reasoningTokens)} Token · {formatMoney(costs.reasoningOutputUsd, costs.reasoningOutputUsd * fx, currency)}
        {" · "}长上下文溢价 {formatMoney(costs.longContextPremiumUsd, costs.longContextPremiumUsd * fx, currency)}
      </p>
      <h3 className="font-medium text-quota-primary">历史调价周期（单价 USD / 百万 Token）</h3>
      {model.pricePeriods.length === 0 ? <p className="text-quota-secondary">本周期无已定价请求</p> : (
        <table className="w-full whitespace-nowrap text-left">
          <thead className="text-xs text-quota-secondary"><tr>
            <th className="py-1.5">生效区间</th><th>单价（输入 / 缓存读 / 缓存写 / 输出）</th>
            <th className="text-right">请求</th><th className="text-right">等效费用</th>
          </tr></thead>
          <tbody className="divide-y divide-quota-border">
            {model.pricePeriods.map((period) => (
              <tr key={period.version}>
                <td className="py-2 pr-3">
                  <div>{period.effectiveFromMs === null ? "无起始限制" : new Date(period.effectiveFromMs).toLocaleDateString("zh-CN")}
                    {" → "}{period.effectiveToMs === null ? "无结束限制" : new Date(period.effectiveToMs).toLocaleDateString("zh-CN")}
                  </div>
                  <div className="max-w-56 truncate text-xs text-quota-muted" title={period.version}>{period.version}</div>
                </td>
                <td>{pricingFields.map(({ key }) => "$" + period[key]).join(" / ")}</td>
                <td className="text-right">{period.requests}</td>
                <td className="text-right">{formatMoney(period.equivalentUsd, period.equivalentUsd * fx, currency)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}
