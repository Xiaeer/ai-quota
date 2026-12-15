export type ProviderId = "antigravity" | "codex";
export type ServiceTier = "standard" | "fast" | "flex" | "ultrafast" | "unknown";
export type WindowKind = "five_hour" | "weekly" | "other";
export type CurrencyMode = "both" | "usd" | "cny";
export type ThemePreference = "dark" | "light" | "system";
export type ResolvedTheme = "dark" | "light";
export type FreshnessState = "live" | "stale" | "expired" | "offline-estimated" | "empty";
export type ForecastStatus =
  | "estimated"
  | "resets-first"
  | "insufficient-data"
  | "no-consumption"
  | "stale"
  | "expired"
  | "exhausted"
  | "unavailable";
export type CapacityConfidence = "reliable" | "low-sample" | "unavailable";
export type AntiNerfStatus = "normal" | "tightening" | "generous" | "insufficient";
export type ThrottleStatus = "normal" | "slow" | "throttled" | "no-data";
export type PillHealthTone = "good" | "warning" | "danger" | "stale" | "empty";

export interface ForecastEstimateSnapshot {
  percentagePointsPerHour: number;
  estimatedExhaustedAtMs: number;
  observedAtMs: number;
  sampleCount: number;
  observedDurationMs: number;
}

export interface ForecastView {
  status: ForecastStatus;
  percentagePointsPerHour: number | null;
  estimatedExhaustedAtMs: number | null;
  sampleCount: number;
  observedDurationMs: number;
  percentagePointChange: number | null;
  lookbackMs: number;
  insufficientReason: string | null;
  lastEstimate: ForecastEstimateSnapshot | null;
  summaryText: string;
}

export interface QuotaCardView {
  bucketId: string;
  label: string;
  windowKind: WindowKind;
  windowDurationMins: number | null;
  remainingPercent: number | null;
  usedPercent: number | null;
  resetAtMs: number | null;
  resetInSecs: number | null;
  observedAtMs: number | null;
  freshness: FreshnessState;
  isEstimated: boolean;
  isIdleFull: boolean;
  disabled: boolean;
  windowMode: string;
  forecast: ForecastView;
}

export interface CapacityEstimateView {
  usedInputTokens: number;
  uncachedInputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  cacheHitRatePct: number;
  inferredFullWeekInputTokens: number | null;
  inferredRemainingInputTokens: number | null;
  confidence: CapacityConfidence;
  note: string;
}

export interface WeeklyCycleModelShare {
  modelId: string;
  displayName: string;
  serviceTier: ServiceTier;
  requests: number;
  totalTokens: number;
  costUsd: number;
  costSharePct: number;
  tokenSharePct: number;
}

export interface WeeklyCyclePoint {
  cycleStartMs: number;
  cycleEndMs: number;
  label: string;
  maxUsedPercent: number;
  usedInputTokens: number;
  usedTotalTokens?: number | null;
  requests?: number | null;
  usedUncachedInputTokens?: number | null;
  usedCacheReadTokens?: number | null;
  usedCacheWriteTokens?: number | null;
  usedOutputTokens?: number | null;
  usedReasoningTokens?: number | null;
  cacheHitRatePct: number;
  usedCostUsd: number;
  inferredFullWeekUsd: number | null;
  inferredFullWeekInputTokens: number | null;
  inferredFullWeekTotalTokens?: number | null;
  models?: WeeklyCycleModelShare[];
  isCurrent?: boolean;
  isCurrentPlan?: boolean;
  windowMode?: string;
  planTier?: string | null;
}

export interface AntiNerfView {
  usedCycleUsd: number;
  usedCycleCny: number;
  inferredFullWeekUsd: number | null;
  inferredFullWeekCny: number | null;
  baseline4wUsd: number | null;
  baseline4wCny: number | null;
  baselineSampleCount?: number;
  deltaVsBaselinePct: number | null;
  cacheHitDeltaPct: number | null;
  status: AntiNerfStatus;
  coveragePercent: number;
  note: string;
  historyWeeks: WeeklyCyclePoint[];
}

export interface TpsSamplePoint {
  timestampMs: number;
  model: string;
  serviceTier: ServiceTier;
  tps: number;
  outputTokens: number;
  durationSecs: number;
}

export interface AntiThrottleView {
  primaryModel: string;
  serviceTier: ServiceTier;
  lastTps: number | null;
  lastTpsAtMs: number | null;
  lastTpsIsStale: boolean;
  cycleMeanTps: number | null;
  baseline7dTps: number | null;
  baseline7dP50Tps: number | null;
  baseline7dP90Tps: number | null;
  deltaVsBaselinePct: number | null;
  timedSamples: number;
  totalRequests: number;
  status: ThrottleStatus;
  recentSparkline: TpsSamplePoint[];
  history7dSamples: TpsSamplePoint[];
}

export interface TokenEquivalentCostsView {
  inputUsd: number;
  uncachedInputUsd: number;
  cachedInputUsd: number;
  cacheWriteInputUsd: number;
  outputUsd: number;
  reasoningOutputUsd: number;
  longContextPremiumUsd: number;
}

export interface UsageAggregateView {
  requests: number;
  uncachedInputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  totalInputTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  totalTokens: number;
  cacheHitRatePct: number;
  totalCostUsd: number;
  totalCostCny: number;
  cacheSavingsUsd: number;
  cacheSavingsCny: number;
  tokenCosts: TokenEquivalentCostsView;
  pricedTokens: number;
  unpricedTokens: number;
  coveragePercent: number;
  estimatedRequests: number;
  longContextRequests: number;
  timedRequests: number;
  avgTps: number | null;
  lastTps: number | null;
  lastTpsAtMs: number | null;
}

export interface PricePeriodSummaryView {
  version: string;
  serviceTier: ServiceTier;
  effectiveFromMs: number | null;
  effectiveToMs: number | null;
  inputPerM: number;
  cacheReadPerM: number;
  cacheWritePerM: number;
  outputPerM: number;
  requests: number;
  equivalentUsd: number;
}

export interface ModelBreakdownView {
  modelId: string;
  normalizedModel: string | null;
  displayName: string;
  vendor: string;
  serviceTier: ServiceTier;
  pricingSource: string;
  costSharePct: number;
  stats: UsageAggregateView;
  pricePeriods: PricePeriodSummaryView[];
  recentSparkline: TpsSamplePoint[];
  baseline7dTps: number | null;
  throttleStatus: ThrottleStatus;
}

export interface WindowBundleView {
  fiveHour: UsageAggregateView;
  fiveHourStartMs: number;
  fiveHourIsQuotaAligned: boolean;
  today: UsageAggregateView;
  thisWeek: UsageAggregateView;
  thisWeekStartMs: number;
  thisWeekEndMs: number;
  thisWeekIsQuotaAligned: boolean;
  rolling7d: UsageAggregateView;
  allTime: UsageAggregateView;
}

export interface DailyPointView {
  date: string;
  costUsd: number;
  costCny: number;
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  requests: number;
  cacheHitRatePct: number;
}

export interface WeeklyPointView {
  isoYear: number;
  isoWeek: number;
  weekStart: string;
  weekEnd: string;
  activeDays: number;
  wowCostDeltaPct: number | null;
  costUsd: number;
  costCny: number;
  totalTokens: number;
  requests: number;
  cacheHitRatePct: number;
}

export interface SessionSummaryView {
  sessionId: string;
  provider: ProviderId;
  source: string;
  title: string | null;
  primaryModel: string;
  firstAtMs: number;
  lastAtMs: number;
  requests: number;
  totalTokens: number;
  cacheHitRatePct: number;
  costUsd: number;
  costCny: number;
}

export interface SessionRequestView {
  id: string;
  timestampMs: number;
  model: string;
  serviceTier: ServiceTier;
  totalInputTokens: number;
  uncachedInputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  cacheHitRatePct: number;
  outputTokens: number;
  reasoningTokens: number;
  durationMs: number | null;
  outputDurationMs: number | null;
  tps: number | null;
}

export interface SessionRequestsPage {
  items: SessionRequestView[];
  nextCursor: string | null;
}

export interface SourceSummaryView {
  source: string;
  sessions: number;
  requests: number;
  totalTokens: number;
  costUsd: number;
  costCny: number;
}

export interface ProviderDiagnostics {
  filesScanned: number;
  parseErrors: number;
  oversizedLines: number;
  invalidRecords: number;
  statuslineConfigured: boolean | null;
  statuslineState: "missing" | "configured" | "disabled" | "other-hook" | "unreadable" | null;
  statuslineSnapshotAtMs: number | null;
  warnings: string[];
}

export interface ProviderView {
  provider: ProviderId;
  displayName: string;
  enabled: boolean;
  planTier: string | null;
  subscriptionMonthlyUsd: number;
  freshness: FreshnessState;
  snapshotAgeSecs: number | null;
  weeklyQuotaOnly?: boolean;
  fiveHourQuota: QuotaCardView | null;
  weeklyQuota: QuotaCardView | null;
  secondaryBuckets: QuotaCardView[];
  capacity: CapacityEstimateView;
  antiNerf: AntiNerfView;
  antiThrottle: AntiThrottleView;
  tpsByModelTier: AntiThrottleView[];
  windows: WindowBundleView;
  modelsThisWeek: ModelBreakdownView[];
  models5h: ModelBreakdownView[];
  modelsToday: ModelBreakdownView[];
  modelsRolling7d: ModelBreakdownView[];
  daily: DailyPointView[];
  weekly: WeeklyPointView[];
  sessions: SessionSummaryView[];
  sessionsByTokens: SessionSummaryView[];
  sessionsByTime: SessionSummaryView[];
  sources: SourceSummaryView[];
  diagnostics: ProviderDiagnostics;
}

export interface CombinedDailyPoint {
  date: string;
  antigravityUsd: number;
  codexUsd: number;
  totalUsd: number;
  totalTokens: number;
}

export interface CombinedSummaryView {
  weeklyCostUsd: number;
  weeklyCostCny: number;
  todayCostUsd: number;
  todayCostCny: number;
  monthlyProjectedUsd: number;
  monthlyProjectedCny: number;
  combinedSubscriptionMonthlyUsd: number;
  roiMultiplier: number | null;
  totalCacheSavingsUsd: number;
  totalCacheSavingsCny: number;
  overallCacheHitRatePct: number;
  combinedDaily: CombinedDailyPoint[];
}

export interface DashboardViewModel {
  revision: number;
  generatedAtMs: number;
  streamId?: string;
  localDate: string;
  usageHistoryFrom: string;
  currency: CurrencyMode;
  usdToCny: number;
  combined: CombinedSummaryView;
  providers: ProviderView[];
  catalogDate: string;
  pricingRevision?: number;
  pricingWarning?: string;
}

export interface PillProviderBadge {
  provider: ProviderId;
  shortLabel: string;
  remainingPercent: number | null;
  windowLabel: string;
  resetInSecs: number | null;
  resetAtMs: number | null;
  freshness: FreshnessState;
  lastTps: number | null;
  lastTpsAtMs: number | null;
  throttleStatus: ThrottleStatus;
  tone: PillHealthTone;
  isAlerting: boolean;
}

export interface PillSnapshot {
  revision: number;
  streamId?: string;
  generatedAtMs: number;
  currency: CurrencyMode;
  weeklyTotalUsd: number;
  weeklyTotalCny: number;
  providers: PillProviderBadge[];
  tooltipText: string;
}

export interface ModelPriceOverride {
  displayName: string | null;
  vendor: string | null;
  inputPerM: number;
  cacheReadPerM: number;
  cacheWritePerM: number | null;
  outputPerM: number;
  longContextThreshold: number | null;
  longInputPerM: number | null;
  longCacheReadPerM: number | null;
  longOutputPerM: number | null;
}

export interface WindowCacheConfig {
  panelSeconds: number;
  popoverSeconds: number;
}

export interface AppConfig {
  currency: CurrencyMode;
  usdToCny: number;
  usageRetentionDays: number;
  snapshotRetentionDays: number;
  antigravity: {
    enabled: boolean;
    plan: string;
    customMonthlyUsd: number | null;
    fiveHourBudgetUsd: number | null;
    weeklyBudgetUsd: number | null;
    cliDir: string | null;
    appDir: string | null;
    extraDirs: string[];
    liveFile: string | null;
  };
  codex: {
    enabled: boolean;
    plan: string;
    customMonthlyUsd: number | null;
    codexHome: string | null;
    idleRescanSeconds: number;
  };
  alerts: {
    enabled: boolean;
    lowQuotaThresholdPct: number;
    notifyEarlyExhaustion: boolean;
    notifyThrottle: boolean;
    throttleDropPct: number;
    throttleConsecutiveSamples: number;
  };
  desktop: {
    showPill: boolean;
    pillMode: string;
    pillAutoDock: boolean;
    pillHoverPopover: boolean;
    pillIdleOpacity: number;
    windowCache: WindowCacheConfig;
    pillHideFullscreen: boolean;
    pillX: number | null;
    pillY: number | null;
    globalHotkey: string;
    autostart: boolean;
    performanceLogging: boolean;
    theme: string;
  };
  webServer: {
    enabled: boolean;
    port: number;
  };
  pricing: {
    customFeedUrl: string | null;
    overrides: Record<string, ModelPriceOverride>;
  };
}

export interface WebServerStatus {
  running: boolean;
  port: number;
  url: string | null;
}

export interface EffectivePricingRow {
  modelId: string;
  displayName: string;
  vendor: string;
  source: string;
  matchMode: string;
  inputPerM: number;
  cacheReadPerM: number;
  cacheWritePerM: number;
  outputPerM: number;
  longContextThreshold: number | null;
  fastMultiplier: number | null;
  flexMultiplier: number | null;
  periodCount: number;
  sourceUrl: string | null;
}

export interface OfficialSourceStatus {
  vendor: string;
  url: string;
  ok: boolean;
  parsedModels: number;
  error: string | null;
}

export interface PricingRateTuple {
  inputPerM: number;
  cacheReadPerM: number;
  cacheWritePerM: number;
  outputPerM: number;
}

export interface PricingDiffEntry {
  modelId: string;
  displayName: string;
  vendor: string;
  status: "changed" | "added" | "unchanged";
  current: PricingRateTuple | null;
  fetched: PricingRateTuple;
  sourceUrl: string;
}

export interface PricingDiffReport {
  checkedAtMs: number;
  sources: OfficialSourceStatus[];
  entries: PricingDiffEntry[];
  proposedToml: string | null;
  fileVersion: string | null;
}
