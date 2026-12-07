# AI Quota 统一本地 Token 与额度监控平台实施计划

> **协作与交接说明（Self-Contained Plan）**
>
> 本计划可直接由 **Antigravity (Gemini)** 或 **Codex (GPT)** 分阶段或全程执行。
> Antigravity 原实现使用 Rust，Codex 原实现使用 TypeScript 和 Node 22。

## Goal Description

AI Quota 使用**单一 Rust 引擎 (`quota-core`) + 插件化 Provider + Tauri 2 轻量桌面端（React 19 + Tailwind CSS v4）+ 同源极速 CLI** 统一 Antigravity 与 Codex 的终端统计功能。

1. **架构统一与性能优先**：底层共享同一套事件驱动增量监听、统一 SQLite 持久化账本、声明式历史分段定价、额度耗尽预测与预警引擎；Antigravity 与 Codex 仅作为业务 Provider 插件接入，后续扩展 Claude Code / Cursor 零架构改动。
2. **四大核心决策首屏直出（零折叠）**：
   - **计划使用时间**：5h 与周剩余额度进度条、精确重置倒计时与耗尽时间预测。
   - **每周用量心里有底**：主模型本周期输入 Token、缓存命中率，以及按当前周已用比例自动反推的「满周估算可用输入 / 剩余可用输入」。
   - **防暗改降额雷达**：本周期 100% 满周 API 等价估值（USD + CNY）与历周归档基线对比（并附缓存命中率变化对照，避免误判）。
   - **防暗中限速监控**：模型输出 TPS（上次 / 本周期均值 / 有效计时样本比）、相对近 7 天基线的偏离标记，以及最近 10 次请求迷你折线（Sparkline）。
3. **三态渐进式桌面体验 + 精简 CLI + 可选只读浏览器大盘**：
   - **系统托盘 + 可选悬浮迷你胶囊（Floating Pill）**：支持自由拖拽、吸边收起、空闲降透明度、全屏应用自动避让、一键关闭。
   - **毛玻璃快查弹窗（Popover）**：点击托盘/胶囊或按 `Alt+Shift+Q` 瞬间弹出，失焦或按 `Esc` 自动收起；顶部合并总账（双币等效价值、综合订阅回本倍率、缓存节省），下方双平台独立卡片保留各自专属指标。
   - **深度复盘大盘（Dashboard）**：按需展开，包含防降额历周演变图、防限速 TPS 时序图、热力图、会话排行、可视化价格覆盖与设置中心；支持一键开启 `127.0.0.1` 本地只读 WebUI 访问。
   - **独立原生 CLI (`ai-quota-cli.exe`)**：冷启动 `< 10ms`，承接 Antigravity 官方 `statusLine` 300ms 高频钩子、`setup-statusline`、`--once` 与 `--json`。
4. **100% 本地只读安全红线**：
   - 严禁代理抓包、协议拦截、进程注入、读取账号 Token/Cookie 或向 Google/OpenAI 发任何请求。
   - 所有原始日志与 Codex `logs_2.sqlite` 均严格以只读模式访问；独立账本 `~/.ai-quota/ledger.sqlite` 仅保存脱敏后的数值统计元数据，绝不保存 Prompt、回复内容或代码。

---

## User Review Required

> [!IMPORTANT]
> **核心语义对齐（合并避坑点）**：两个旧项目的原始日志中 `input_tokens` 含义相反——Antigravity 的 `input_tokens` 仅为**未缓存新增输入**，而 Codex 的 `input_tokens` 为**总输入（已包含缓存读与缓存写）**。本计划在统一事件模型 `UsageEvent` 中强制落盘**互斥、无歧义的原子字段**（`uncached_input_tokens` / `cache_read_tokens` / `cache_write_tokens` / `output_tokens` / `reasoning_tokens`），由各 Provider 在解析边界一次性归一化，彻底杜绝双算或重复扣减。

> [!IMPORTANT]
> **CLI 与桌面主程序分离为两个可执行文件**：Antigravity CLI 在 Windows 上通过 `cmd /c` 最高每 300ms 调用一次 `statusLine` 命令。因此必须保持独立控制台程序 `ai-quota-cli.exe`（仅链接 `quota-core`，无 GUI/WebView 依赖），打包时与 `ai-quota-desktop.exe` 同目录发布，避免启动桌面宿主带来的黑框闪烁或延迟。

> [!WARNING]
> **官方价格页手动更新策略**：日常运行 **100% 零网络请求**；仅当用户在设置页手动点击「检查官方价格更新」时，向内置的固定官方公开文档页（Google Gemini / OpenAI / Anthropic）发只读 HTTPS GET（零鉴权、零账号关联），经专用解析器提取并校验后，**先在 UI 展示新旧单价 Diff 预览，经用户确认后再原子写入 `~/.ai-quota/pricing.fetched.toml`**；若官网改版导致解析失败，则安全回退保留现有价格并支持一键打开官方页面在 UI 内微调。

> [!NOTE]
> **本机工具链基线**：`rustc 1.97.1`、`cargo 1.97.1`、`node v22.19.0`、`npm 11.6.0`（Windows + 原生 WebView2）。

---

## Architecture Overview

```mermaid
flowchart TD
    subgraph Sources["Local Read-Only Data Sources"]
        AGY_LOGS["~/.gemini/antigravity-cli & antigravity brain/**/transcript.jsonl"]
        AGY_LIVE["~/.gemini/agy-quota-live.json (Official statusLine stdin)"]
        CDX_LOGS["~/.codex/sessions & archived_sessions/**/*.jsonl"]
        CDX_DB["~/.codex/logs_2.sqlite (SQLITE_OPEN_READ_ONLY)"]
    end

    subgraph Core["crates/quota-core (Single Rust Engine)"]
        PROV_AGY["providers/antigravity.rs"]
        PROV_CDX["providers/codex.rs"]
        WATCH["watcher.rs (notify + 750ms debounce + 5s min gap + 30s idle)"]
        LEDGER["ledger.rs (~/.ai-quota/ledger.sqlite)"]
        PRICE["pricing.rs (default TOML < fetched cache < user override)"]
        FORECAST["forecast.rs (Burn-Rate + Capacity + Anti-Nerf + Anti-Throttle)"]
        AGG["aggregator.rs (DashboardViewModel + PillSnapshot)"]
        ALERT["alerts.rs (Threshold / Exhaustion / Throttle Cooldown)"]
    end

    subgraph Surfaces["Thin Delivery Surfaces"]
        CLI["crates/quota-cli (ai-quota-cli.exe: statusline / --once / --json)"]
        DESKTOP["crates/quota-desktop (Tauri 2: Tray + Hotkey + Vibrancy + Toast)"]
        WEB["web_server.rs (Optional 127.0.0.1 Axum HTTP + SSE)"]
    end

    subgraph Frontend["ui/ (React 19 + TypeScript + Tailwind CSS v4)"]
        PILL["PillApp (Floating Capsule)"]
        POPOVER["PopoverApp (4-Decision Quick View)"]
        DASH["DashboardApp (Anti-Nerf / Anti-Throttle / Settings)"]
    end

    AGY_LOGS --> PROV_AGY
    AGY_LIVE --> PROV_AGY
    CDX_LOGS --> PROV_CDX
    CDX_DB --> PROV_CDX

    WATCH --> PROV_AGY
    WATCH --> PROV_CDX
    PROV_AGY --> LEDGER
    PROV_CDX --> LEDGER
    LEDGER --> PRICE
    PRICE --> FORECAST
    FORECAST --> AGG
    AGG --> ALERT

    AGG --> CLI
    AGG --> DESKTOP
    ALERT --> DESKTOP
    AGG --> WEB
    DESKTOP --> PILL
    DESKTOP --> POPOVER
    DESKTOP --> DASH
    WEB --> DASH
```

---

## Proposed Changes

本计划按依赖顺序划分为 **3 个可独立编译验收的阶段**，并支持**单代理连续执行**或**双代理分工接力**（例如 Phase 1 交由 Codex/GPT 执行并对拍测试，Phase 2 & 3 切回 Antigravity 精雕桌面交互与 UI）。

---

### Workspace & Unified Pricing Configuration

#### [NEW] `Cargo.toml`
建立 Rust Workspace，管理 `crates/quota-core`、`crates/quota-cli`、`crates/quota-desktop` 三个 crate，统一依赖版本（`serde`、`serde_json`、`toml`、`chrono`、`anyhow`、`rusqlite` with `bundled`、`notify`、`rayon`、`tokio`、`clap`、`dirs`），release profile 开启 `lto = "thin"`、`strip = true`、`opt-level = 3`。

#### [NEW] `config/pricing.default.toml`
将 Antigravity 与 Codex 原实现中的全部内置单价合并为一份声明式 TOML，通过 `include_str!` 编译内嵌。两者共用以下 TOML 结构。

```toml
schema_version = 1
catalog_date = "2026-11-29"

# 1. Antigravity 常见模型（支持前缀/连字符归一化匹配 + >200K 长上下文绝对单价）
[[models]]
id = "gemini-4-neon"
display_name = "Gemini 4 Neon"
vendor = "Google"
match_mode = "prefix"
input_per_m = 3.00
cache_read_per_m = 0.15
cache_write_per_m = 3.75
output_per_m = 15.00

[[models]]
id = "gemini-3.1-pro"
display_name = "Gemini 3.1 Pro"
vendor = "Google"
match_mode = "prefix"
input_per_m = 2.00
cache_read_per_m = 0.20
cache_write_per_m = 2.50
output_per_m = 12.00
long_context_threshold = 200000
long_input_per_m = 4.00
long_cache_read_per_m = 0.40
long_output_per_m = 18.00

# 2. Codex 历史分段生效单价（精确匹配 + 日期快照后缀 -YYYY-MM-DD + >272K 倍率 + ServiceTier）
[[models]]
id = "gpt-6.2-sol"
display_name = "GPT-6.2 Sol"
vendor = "OpenAI"
match_mode = "exact_or_dated"
long_context_threshold = 272000
long_context_input_multiplier = 2.0
long_context_output_multiplier = 1.5
fast_multiplier = 2.0
fast_effective_from = "2026-07-30T00:00:00Z"
flex_supported = false
ultrafast_tiers = [
  { multiplier = 3.0, effective_from = "2026-11-17T00:00:00Z", effective_to = "2027-03-01T08:00:00Z" },
  { multiplier = 6.0, effective_from = "2027-03-01T08:00:00Z" }
]
[[models.periods]]
version = "gpt-6.2-sol@2026-11-17"
effective_from = "2026-11-17T00:00:00Z"
input_per_m = 2.00
cache_read_per_m = 0.10
cache_write_per_m = 2.50
output_per_m = 10.00
```

必须完整迁移两项目全部已验证模型条目：
- **Antigravity**：`gemini-4-neon/carbon/argon/hydrogen`、`gemini-3.1-pro`、`gemini-3-pro`、`gemini-3.8/3.7/3.6-flash`、`gemini-3.5/3.1-flash-lite`、`gemini-3-flash`、`gemini-2.5-pro/flash/flash-lite`、`claude-opus-5.5`、`claude-sonnet-5.5`、`claude-opus-4.8/4.7/4.6/4.5`、`claude-sonnet-4.6/4.5/4`、`claude-haiku-4.5`、`gpt-oss-120b`。
- **Codex**：`gpt-5.6-sol`（含 `2026-07-09` 与 `2026-08-21` 两段 + 别名 `gpt-5.6`）、`gpt-5.6-terra`（`07-09` & `07-30`）、`gpt-5.6-luna`（`07-09` & `07-30`）、`gpt-5.5`、`gpt-5.4`、`gpt-5.4-mini`、`gpt-5.3-codex`、`gpt-6-astra`、`gpt-6.1-sol`、`gpt-6.1-terra`、`gpt-6-sol`、`gpt-6-luna`、`gpt-6.2-astra`、`gpt-6.2-sol`。

---

### Phase 1: Unified Rust Core Engine (`crates/quota-core`)

#### [NEW] `crates/quota-core/src/model.rs`
定义全系统唯一领域模型与前后端共享 JSON ViewModel 契约（`#[serde(rename_all = "camelCase")]`，与 TypeScript 类型一一对应）：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    Antigravity,
    Codex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceTier {
    Standard,
    Fast,
    Flex,
    Ultrafast,
    Unknown,
}

/// 归一化后的单次模型调用原子事件（输入三项严格互斥，绝不双算）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageEvent {
    pub id: String,
    pub provider: ProviderId,
    pub source: String,                // "cli" | "app" | "rollout" | "custom"
    pub session_id: String,
    pub session_title: Option<String>,
    pub timestamp_ms: i64,
    pub model: String,
    pub service_tier: ServiceTier,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,            // 总输出（含 reasoning_tokens）
    pub reasoning_tokens: u64,         // output_tokens 的子集，默认 0
    pub duration_ms: Option<f64>,      // 请求级耗时
    pub output_duration_ms: Option<f64>, // 优先用于计算输出 TPS 的真实输出耗时
    pub response_end_ms: Option<i64>,
    pub response_received_at_ms: Option<i64>,
    pub limit_ids: Vec<String>,        // Codex 归属桶列表，AGY 为空或 ["gemini"]
    pub source_path: String,
    pub source_line: u64,
}
```

以及前端直接消费的 **`DashboardViewModel`**（核心聚焦四大决策模块）：
- `generatedAtMs`, `currency`, `usdToCny`
- `combinedSummary`: `weeklyCostUsd`, `weeklyCostCny`, `monthlyProjectedUsd`, `combinedSubscriptionUsd`, `roiMultiplier`, `totalCacheSavingsUsd`, `overallCacheHitRate`
- `providers: Vec<ProviderView>`，每个 `ProviderView` 包含：
  - `provider`, `displayName`, `planTier`, `freshness: "live" | "stale" | "expired" | "empty"`, `snapshotAgeSecs`, `diagnostics`
  - **决策 1（时间规划）**：`fiveHourQuota: Option<QuotaCardView>`, `weeklyQuota: Option<QuotaCardView>`, `secondaryBuckets: Vec<QuotaCardView>`（如 AGY 的 `3P` 桶，折叠徽章用）
  - **决策 2（容量摸底）**：`capacity: CapacityEstimateView`（`usedInputTokens`, `cacheHitRatePct`, `inferredFullWeekInputTokens: Option<u64>`, `inferredRemainingInputTokens: Option<u64>`, `confidence: "reliable" | "low-sample" | "unavailable"`）
  - **决策 3（防降额雷达）**：`antiNerf: AntiNerfView`（`usedCycleUsd`, `inferredFullWeekUsd`, `inferredFullWeekCny`, `baseline4wUsd`, `deltaVsBaselinePct`, `cacheHitDeltaPct`, `status: "normal" | "tightening" | "generous" | "insufficient"`, `historyWeeks: Vec<WeeklyCyclePoint>`）
  - **决策 4（防限速监控）**：`antiThrottle: AntiThrottleView`（`primaryModel`, `serviceTier`, `lastTps`, `cycleMeanTps`, `baseline7dTps`, `deltaVsBaselinePct`, `timedSamples`, `totalRequests`, `status: "normal" | "slow" | "throttled" | "no-data"`, `recentSparkline: Vec<TpsSamplePoint>`）
  - **按需展开的详单**：`windows`（5h / 今日 / 本周期 / 近7天 / 全部）、`models`（支持按模型 & ServiceTier 切换，含分项 Token 等价金额、历史调价段、价格覆盖率）、`daily`、`weekly`、`sessions`、`sources`（AGY CLI vs App）。
- 轻量胶囊推送结构 **`PillSnapshot`**：仅含两平台最紧缺窗口百分比、重置倒计时、状态色、本周合计金额与最近 TPS（单条 `< 400 bytes`），确保后台零重绘负担。

#### [NEW] `crates/quota-core/src/ledger.rs`
统一 SQLite 持久化账本（默认 `~/.ai-quota/ledger.sqlite`，支持 `AI_QUOTA_DATA_DIR` 覆盖，启用 `WAL` + `busy_timeout = 5000`）：

```sql
CREATE TABLE IF NOT EXISTS usage_events (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    source TEXT NOT NULL,
    session_id TEXT NOT NULL,
    session_title TEXT,
    timestamp_ms INTEGER NOT NULL,
    model TEXT NOT NULL,
    service_tier TEXT NOT NULL,
    uncached_input_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    duration_ms REAL,
    output_duration_ms REAL,
    response_end_ms INTEGER,
    response_received_at_ms INTEGER,
    limit_ids_json TEXT NOT NULL,
    source_path TEXT NOT NULL,
    source_line INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_usage_provider_time ON usage_events(provider, timestamp_ms);

CREATE TABLE IF NOT EXISTS quota_snapshots (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    bucket_label TEXT,
    bucket_kind TEXT NOT NULL,         -- 'account' | 'model' | 'other'
    source_kind TEXT NOT NULL,         -- 'statusline' | 'rollout' | 'structured-log'
    is_account_primary INTEGER NOT NULL,
    plan_tier TEXT,
    window_kind TEXT NOT NULL,         -- 'five_hour' | 'weekly' | 'other'
    window_duration_mins INTEGER,
    used_percent REAL,
    reset_at_ms INTEGER,
    disabled INTEGER NOT NULL DEFAULT 0,
    observed_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_quota_provider_time ON quota_snapshots(provider, observed_at_ms);

-- 永久归档每个周周期，专门支撑「防降额雷达」历周对比
CREATE TABLE IF NOT EXISTS weekly_cycle_archive (
    provider TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    cycle_start_ms INTEGER NOT NULL,
    cycle_end_ms INTEGER NOT NULL,
    max_used_percent REAL NOT NULL,
    used_input_tokens INTEGER NOT NULL,
    cache_hit_rate_pct REAL NOT NULL,
    used_cost_usd REAL NOT NULL,
    inferred_full_week_usd REAL,
    inferred_full_week_input_tokens INTEGER,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (provider, bucket_id, cycle_start_ms)
) STRICT;

-- 增量扫描游标（含 JSONL 字节偏移、parser 状态 checkpoint 及 logs_2.sqlite max_id）
CREATE TABLE IF NOT EXISTS scan_checkpoints (
    key TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    file_identity TEXT NOT NULL,
    mtime_ms INTEGER NOT NULL,
    byte_offset INTEGER NOT NULL,
    line_number INTEGER NOT NULL,
    parser_state_json TEXT,
    updated_at_ms INTEGER NOT NULL
) STRICT;
```

保留策略：
- `usage_events`：默认保留 **90 天**（可配置，支持近 30 天趋势与 7 天 TPS 基线，即使原会话被清理仍保留历史用量）。
- `quota_snapshots`：高密度保留 **14 天**（用于 5h/周速率预测与重启恢复）。
- `weekly_cycle_archive`：**永久保留**（每周期仅一行，体积极小，支持长期防降额监控）。

#### [NEW] `crates/quota-core/src/providers/antigravity.rs`
完整迁移并升级 Antigravity 原实现的日志解析模块与 `quota.rs`。
- **增量扫描升级**：对 `transcript.jsonl` / `chunks/transcript/*.jsonl` 使用 `scan_checkpoints` 记录 `(byte_offset, pending_timing, seen_steps, title)`，不再每次轮询全量重扫；当检测到文件截断、轮转或 chunk 新增时自动回退重扫该会话。
- **保持 100% 原口径**：`(conversation_id, step_index)` 全局去重；`PLANNER_RESPONSE` → 紧邻 `GENERIC`（`step_index == prev + 1` 且 `1.0s <= secs <= 1800.0s`、`0.5 <= tps <= 2500.0`）提取 `output_duration_ms`；首个 `USER_INPUT` 提取 42 列宽会话标题。
- **官方 `statusLine` 桥接**：完整复用 `parse_statusline_payload`、`configure_agy_statusline`、`is_idle_full`、多桶分类（`gemini-5h` / `gemini-weekly` / `3p-*`），写入 `~/.gemini/agy-quota-live.json` 并落库 `quota_snapshots`，使 Antigravity 也获得历史快照与耗尽速率预测。

#### [NEW] `crates/quota-core/src/providers/codex.rs`
完整迁移 Codex 原实现的核心模块至 Rust，保持严格只读与 100% 数值一致。
- **流式行缓冲（1 MiB 软上限 + 16 MiB 硬上限）**：移植 `jsonlLineBuffer.ts`，跳过超长无关行并单独统计 `oversized_lines`。
- **有状态 `RolloutLineParser` + 序列化 Checkpoint**：移植 `logParser.ts`、`requestTiming.ts`、`outputItemTiming.ts`、`bucketAssociation.ts`，完整保留：
  - 子代理回放抑制状态机（`awaiting_session_meta` → `suppressing_replay` → `inter_agent_communication_metadata.trigger_turn == true` → `live`）。
  - 重复 `total_token_usage` 签名去重（去重 Token 但仍保留 `rate_limits` 快照）。
  - `uncached_input = input - cached - cache_write`（负值或 `reasoning > output` 标为 `invalid_records` 并剔除）。
  - 非推理输出项区间并集计时 `OutputItemTiming`（用于精确计算 Codex 输出 TPS）。
- **`logs_2.sqlite` 严格只读查询**：以 `OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX` 打开，移植 `inspectStructuredQuotaChanges`（`MAX(id)` 游标快路径）、`readLatestStructuredQuota`、`readStructuredQuotaRange` 以及 `matchHttpResponseTimings`（`/responses` POST 200 响应耗时关联）。

#### [NEW] `crates/quota-core/src/pricing.rs`
三层定价加载与解析引擎：
1. **优先级**：`编译内置 pricing.default.toml` < `手动拉取缓存 ~/.ai-quota/pricing.fetched.toml` < `用户本地覆盖 ~/.ai-quota/pricing.override.toml` < `桌面设置 config.toml 中的 pricing.overrides`。独立文件使用 `[overrides."模型 ID"]` 表，单价以 USD / 百万 Token 计。
2. **规则兼容**：
   - 支持 Codex 的**请求发生时间历史分段查询**（左闭右开 `[effective_from, effective_to)`）、`-\d{4}-\d{2}-\d{2}` 快照归一化、别名表（`gpt-5.6 -> gpt-5.6-sol`）、ServiceTier 倍率（`fast` 2×、`flex` 0.5× 且 GPT-6.2 标记未定价、`ultrafast` 3×/6× 按太平洋时间分界）、`>272K` 全单输入 2×/输出 1.5×。
   - 支持 Antigravity 的前缀/子串/连字符归一化匹配、`>200K` 显式长上下文单价；未命中模型记录 `is_priced = false`（计入价格覆盖率，Antigravity 可选附带兜底估算并明确标注 `估算`）。
3. **官方价格页手动更新器（离线安全 + Diff 预览确认）**：
   - 日常运行 0 网络请求；仅用户手动点击「检查官方价格更新」或执行 `ai-quota-cli pricing --check-update` 时，并发只读 GET 以下固定公开官方价格页（无鉴权、无 Cookie，并支持可选自定义静态 TOML URL）：
     - OpenAI API Pricing：`https://developers.openai.com/api/docs/pricing`
     - Google Gemini API Pricing：`https://ai.google.dev/gemini-api/docs/pricing`
     - Anthropic Claude Pricing：`https://docs.anthropic.com/en/docs/about-claude/pricing`
   - 每家维护独立轻量解析器（优先解析公开 Markdown / 语义化 HTML 表格），提取 `(model_id, input, cache_read, cache_write, output, long_context)` 并执行合法性校验（有限非负数、合理区间 `< $1000/1M`）。
   - **绝不静默覆盖**：返回结构化 `PricingDiffReport`（新增/涨跌/未变化/解析失败来源），在 UI 弹出新旧单价对比确认后，再原子写入 `~/.ai-quota/pricing.fetched.toml` 并触发重算；任何网络或改版解析失败均保持旧价格不变，并提供一键在浏览器打开官网价格页的兜底入口。

#### [NEW] `crates/quota-core/src/forecast.rs`
整合四大智能分析引擎：
1. **额度耗尽预测（移植 `quotaForecast.ts` 并扩展至双平台）**：
   - 15m / 30m / 60m 自适应回看窗口，`minSamples = 3`、`minObservationMs = 5m`、`minChange = 2pp (5h) / 1pp (weekly)`。
   - 完整状态机：`estimated` / `resets-first` / `insufficient-data` / `no-consumption` / `stale` (>5m) / `expired` / `exhausted` / `unavailable`；支持重启后从 `quota_snapshots` 重放恢复 `lastEstimate`。
   - 完整移植 Codex `fixed` vs `rolling` 周窗口判定与 `splitConfigurationSegments` / `splitQuotaEpochs`。
2. **容量摸底反推（决策 2）**：
   - 当周额度未过期且 `used_percent >= 3.0` 时，`inferred_full_week_input = used_input / (used_percent / 100.0)`，`inferred_remaining_input = inferred_full_week_input.saturating_sub(used_input)`；`0 < used_percent < 3.0` 标为 `low-sample`。
3. **防降额基线对比（决策 3）**：
   - 读取 `weekly_cycle_archive` 中同 `(provider, bucket_id)` 最近 4 个已有效归档周（`max_used_percent >= 10.0`）的 `inferred_full_week_usd` 均值作为 `baseline_4w_usd`。
   - 当本周期 `used_percent >= 10.0` 且存在基线时，计算 `delta_vs_baseline_pct` 与 `cache_hit_delta_pct`；低于基线 `15%` 以上标为 `tightening`（同时在 UI 中并列提示缓存率变化供鉴别）。
4. **防限速基线与 Sparkline（决策 4）**：
   - 提取主模型（按当前档位分组）最近 10 条带有效 `output_duration_ms` 的请求生成 `recent_sparkline`。
   - 与近 7 天同 `(provider, model, service_tier)` 的 Token 加权均值 `baseline_7d_tps` 对比：最近 3 次均值低于基线 `35%` 标为 `slow`，低于 `50%` 标为 `throttled`。

#### [NEW] `crates/quota-core/src/watcher.rs` & `alerts.rs` & `config.rs`
- **`watcher.rs`**：基于 `notify` 监听 `~/.gemini/antigravity-cli/brain`、`~/.gemini/antigravity/brain`、`~/.gemini/agy-quota-live.json`、`~/.codex/sessions`、`~/.codex/archived_sessions`、`~/.codex/logs_2.sqlite`，移植 Codex 项目的串行队列调度纪律：**750ms 防抖合并 + 5s 最小自动采集间隔 + 有效更新后 30s 空闲兜底补扫 + 无变化跳过重算与事件广播**。
- **`alerts.rs`**：管理三类 Windows 通知事件（低额度阈值默认 `≤15%`、5h 耗尽早于重置预警、可选持续限速提醒），按 `(provider, bucket_id, reset_at_ms, alert_kind)` 去重冷却，确保同一重置周期内绝不重复刷屏。
- **`config.rs`**：统一配置 `~/.ai-quota/config.toml`（货币模式、汇率、各平台订阅方案与月费、自定义目录、通知开关与阈值、悬浮胶囊行为偏好、全局热键、本地只读 WebUI 开关与端口、可选价格表更新 URL）。

---

### Phase 1: Ultra-Fast Native CLI (`crates/quota-cli`)

#### [NEW] `crates/quota-cli/src/main.rs`
独立轻量二进制 `ai-quota-cli.exe`（仅依赖 `quota-core` + `clap`）：
- `ai-quota-cli statusline [--quiet]`：**极速快路径**（不初始化 SQLite、不扫日志，仅解析 `stdin` JSON、原子更新 `~/.gemini/agy-quota-live.json` 并输出精简状态行，耗时 `< 10ms`）。
- `ai-quota-cli setup-statusline [--uninstall] [--replace]`：自动将 `~/.gemini/antigravity-cli/settings.json` 的 `statusLine.command` 指向本二进制（Windows 原生路径转义，兼容 `cmd /c`）。
- `ai-quota-cli [--once] [--json] [--provider all|antigravity|codex]`：单次输出双平台合并文本快照或完整 `DashboardViewModel` JSON，满足脚本集成与终端速查。
- `ai-quota-cli pricing [--check-update]`：打印当前生效单价或命令行触发手动价格更新。

---

### Phase 2: Tauri 2 Desktop Host (`crates/quota-desktop`)

#### [NEW] `crates/quota-desktop/tauri.conf.json` & `src/main.rs`
构建三窗口协作架构（`tauri` 2.x + `tauri-plugin-global-shortcut` + `tauri-plugin-notification` + `tauri-plugin-single-instance` + `tauri-plugin-autostart` + `window-vibrancy`）：

1. **窗口 1 — `pill`（悬浮迷你胶囊）**：
   - 无边框、透明、置顶（`alwaysOnTop: true`）、不在任务栏显示（`skipTaskbar: true`），初始尺寸 `196 × 32px`。
   - 支持拖拽定位并持久化坐标；启动与显示器热插拔时自动校验所有 Monitor 工作区边界，防窗口移出屏幕外。
   - 支持**贴边自动吸附收起**（靠右/左边缘自动缩为 `6px` 彩色状态微条，鼠标移入滑出展开）与**空闲自动半透明**。
   - 通过 `windows` crate 定时（每 2 秒低开销）检测 `SHQueryUserNotificationState`（`QUNS_BUSY` / `QUNS_RUNNING_D3D_FULL_SCREEN` / `QUNS_PRESENTATION_MODE`），检测到全屏游戏/视频/演示时自动隐藏胶囊，退出全屏后恢复。
2. **窗口 2 — `popover`（毛玻璃快查弹窗）**：
   - 无边框、圆角、Windows 11 Acrylic/Mica 毛玻璃、置顶、`skipTaskbar: true`，宽 `428px`、高度按内容自适应（上限 `680px` 内部滚动）。
   - 点击托盘左键 / 点击胶囊 / 按全局热键 `Alt+Shift+Q` 时智能计算弹出坐标（胶囊旁或任务栏右下角托盘上方，不越界），失焦 (`WindowEvent::Focused(false)`) 或按 `Esc` 立即隐藏（带 150ms  debounce 防点击胶囊切换时闪现重开）。
3. **窗口 3 — `dashboard`（完整复盘大盘）**：
   - 常规窗口（`1120 × 760px`，最小 `900 × 620px`），默认**按需创建/延迟显示**；点击关闭按钮仅隐藏或销毁释放 WebView 内存，保持托盘后台常驻。
4. **系统托盘（Tray）**：
   - 动态 Tooltip 实时展示一行摘要（如 `AGY 5h:85% 周:94% | Codex 5h:24% 周:77%`）。
   - 右键菜单：`打开快查弹窗` / `展开完整大盘` / `显示悬浮胶囊（勾选）` / `胶囊模式（额度 / 额度+TPS）` / `立即刷新` / `打开本地 WebUI` / `开机自启` / `退出`。
5. **零轮询事件推送**：
   - 后端 `watcher` 仅在数据 revision 变化时，向可见窗口推送 `quota:pill-updated`（始终推给可见胶囊）与 `quota:dashboard-updated`（仅在 `popover` 或 `dashboard` 可见时推送，不可见时零前端渲染开销）。

#### [NEW] `crates/quota-desktop/src/commands.rs` & `notify.rs`
- **Tauri IPC Commands**：`get_dashboard_snapshot`、`get_pill_snapshot`、`force_refresh`、`get_config`、`save_config`、`save_pricing_override`、`preview_official_pricing_update`、`apply_pricing_update`、`setup_agy_statusline`、`toggle_pill`、`open_dashboard`、`toggle_web_server`。
- **Windows 原生 Toast 通知 (`notify.rs`)**：消费 `alerts.rs` 产出的预警事件，调用 `tauri-plugin-notification` 推送简洁中文提醒（点击通知可自动呼出 Popover）。

---

### Phase 2 & 3: React 19 + Tailwind CSS v4 Frontend (`ui/`)

#### [NEW] `ui/package.json` & `ui/vite.config.ts`
- 核心依赖：`react@19`、`react-dom@19`、`typescript@5.8`、`tailwindcss@4`、`@tailwindcss/vite`、`lucide-react`、`recharts`（大盘折线/柱状图）、`@tauri-apps/api@2`。
- 多入口或轻量 Hash 路由（`#pill`、`#popover`、`#dashboard`），共用同一构建产物，使 Tauri 窗口与可选本地 HTTP WebUI **100% 复用同一份编译静态文件**。

#### [NEW] `ui/src/transport/client.ts`
统一数据通信层：
- 自动检测 `window.__TAURI_INTERNALS__`：在桌面端走 `@tauri-apps/api` 的 `invoke` + `listen`；在浏览器打开 `127.0.0.1` WebUI 时自动切换 `fetch("/api/v1/snapshot")` + `EventSource("/api/v1/events")`（且浏览器模式为严格只读，自动隐藏桌面专属窗口操作按钮）。

#### [NEW] `ui/src/styles/theme.css`
**Obsidian Glass 设计系统 Token**：
- 基底色：深色主底 `#0F1117`（Acrylic 透明承载）、卡片层 `rgba(255,255,255,0.035)`、1px 微光边框 `rgba(255,255,255,0.08)`；同时提供浅色模式变量跟随系统切换。
- 排版强制规范：所有百分比、Token 数、金额、倒计时、TPS 统一挂载 `.num-tabular`（`font-family: "JetBrains Mono", "Inter", monospace; font-variant-numeric: tabular-nums;`），杜绝数值刷新抖动。
- 语义色：Antigravity 星云蓝紫 (`#60A5FA -> #818CF8`)、Codex 翡翠青绿 (`#34D399 -> #2DD4BF`)；健康态柔绿 (`#22C55E`)、偏低琥珀 (`#F59E0B`)、紧张珊瑚红 (`#EF4444`)、旧快照/旧窗口暖灰黄 (`#CA8A04`) + 显式文字徽章。

#### [NEW] `ui/src/windows/PillApp.tsx`
悬浮迷你胶囊：
- 默认水平胶囊（`✦ 85% ▓▓▓▓░ | ◎ 24% ▓░░░░`），支持切换「额度 + 倒计时/TPS」模式；异常状态（低额度 / 限速）触发极克制的圆点微光呼吸。
- 单击弹出/收起 Popover，按住拖动走 Tauri `startDragging()`，右键呼出快捷菜单，贴边态自动切换为 6px 极细彩色竖条。

#### [NEW] `ui/src/windows/PopoverApp.tsx`
**决策导向的紧凑毛玻璃快查窗（核心高频界面）**：
- **顶部合并总账栏**：本周双平台总等效金额（`$64.2 / ¥465`）+ 综合回本倍率（如 `4.6×`）+ 币种快切按钮 (`$`/`¥`/`双币`) + 手动刷新按钮 + `↗ 大盘` 按钮。
- **双平台同屏卡片（Antigravity + Codex，每卡默认首屏零折叠固定 4 层）**：
  1. **时间规划区**：5h 额度卡 & 周额度卡并排（粗体剩余 `%` + 圆角渐变进度条 + 精确重置倒计时与时刻）+ 紧跟单行**耗尽速率预测**（健康绿字 / 提前耗尽琥珀红预警 / 旧快照暖黄诚实标注）。
  2. **容量摸底区**：主模型可 `< >` 切换（Codex 旁附 `Standard/Fast/Ultrafast` 切换），一行展示 `本周期输入 Token` + `缓存命中率` + 自动反推 **`满周估算可用 / 剩余约可用输入 Token`**。
  3. **防降额监控区**：显示 `满周 100% 等价估值（双币）` + `vs 近4周均值变化徽章` + 悬浮或紧邻标注当周缓存率变动（防误判降额）。
  4. **防限速监控区**：显示 `TPS 上次 / 均值（样本/总请求）` + 右侧内嵌轻量 **SVG 最近 10 次请求 TPS Sparkline** + 相对 7 天基线状态标签（`正常` / `偏慢` / `疑似限速`）。
- **底部按需折叠抽屉 (`展开明细 ▾`)**：展开后展示分项 Token 与对应 API 等价金额（保留 Codex 原版 `2.00M (≈$1.16)` 精华）、推理 Token、价格覆盖率、其他模型列表、AGY 多桶（如 `3P` 桶）及 CLI vs App 来源占比。

#### [NEW] `ui/src/windows/DashboardApp.tsx`
完整复盘大盘（左侧极简导航，4 个核心页面）：
1. **总览 Overview**：4 张合并 KPI 卡（本周等效价值、月度预测与回本倍率、总缓存节省、综合命中率）+ 双平台实时健康卡 + 近 14/30 天双平台堆叠消耗柱状图。
2. **防降额 & 防限速专题（Analytics）**：
   - **防降额雷达图**：历周 100% 满额 API 估值柱状图 + 叠加每周缓存命中率折线 + 反推满周输入 Token 趋势。
   - **防限速 TPS 时序图**：按平台/模型/档位筛选最近请求的 TPS 散点与移动均值曲线，叠加 7 天 P50/P90 基线阴影带。
   - **365 天消耗热力图**：GitHub 风格日历热力图 + 周环比账单表。
3. **平台明细（Antigravity / Codex）**：会话 Top 排行（带搜索与按费用/Token/时间排序）、多窗口对比表、模型成本拆解与历史调价周期明细。
4. **价格表与设置中心（Settings）**：
   - 可视化查看当前生效定价表、新增/编辑本地价格覆盖项、一键手动「检查价格表更新」。
   - 配置汇率、各平台订阅套餐与月费、自定义日志目录。
   - 一键检测/安装/卸载 Antigravity `statusLine` 桥接（展示当前生效状态与快照新鲜度）。
   - 配置悬浮胶囊行为（开关/贴边/透明度/全屏隐藏）、全局热键、Windows 通知阈值、开机自启与本地只读 WebUI 端口开关。

---

### Phase 3: Optional Local Read-Only WebUI (`crates/quota-desktop/src/web_server.rs`)

#### [NEW] `crates/quota-desktop/src/web_server.rs`
- 基于 `axum`（默认关闭，设置在配置中显式开启），**严格仅绑定 `127.0.0.1:<port>`**（拒绝 `0.0.0.0` 暴露局域网）。
- 路由（全部严格只读 `GET`）：
  - `GET /` 及静态资源：直接服务内嵌的 `ui/dist` 产物，打开即为完整 `DashboardApp`（自动进入只读浏览态）。
  - `GET /api/v1/snapshot`：返回完整 `DashboardViewModel` JSON。
  - `GET /api/v1/pill`：返回轻量 `PillSnapshot` JSON（便于外部状态栏/桌面脚本调用）。
  - `GET /api/v1/events`：SSE 实时推送流（与 Tauri Event 复用同一 `tokio::sync::broadcast` 通道）。

---

## Verification Plan

### Automated Tests

以下 PowerShell 命令从仓库根目录运行。

#### Phase 1（Rust 核心 + CLI 数值 100% 对拍）
1. **构建与全量单元测试**：
   ```powershell
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   ```
2. **跨仓库数值对拍回归测试（Golden Parity Tests）**：
   - 在 `crates/quota-core/tests/parity_antigravity.rs` 中复用 Antigravity 原实现的全部合成场景，验证 Token、缓存命中率、>200K 阶梯价、TPS 与周期对齐误差 `< 1e-6`。
   - 在 `crates/quota-core/tests/parity_codex.rs` 中移植 Codex 原实现的核心用例（`pricing.test.ts`、`estimate.test.ts`、`logParser.test.ts`、`outputItemTiming.test.ts`、`quotaForecast.test.ts`、`structuredQuota.test.ts`、`structuredRequestTiming.test.ts`）。重点验证以下行为。
     - GPT-5.6 / 6.x / 6.2 生效日边界（发布前 1ms vs 发布时刻）与 272,000 vs 272,001 长上下文分界；
     - 子代理回放抑制、16 MiB 超长行跳过、重复累计 Token 去重；
     - `logs_2.sqlite` 只读游标增量检测与 `SQLITE_OPEN_READ_ONLY` 不产生任何写入（校验文件 `mtime` 与 WAL 不变）；
     - 耗尽预测各状态转移与防降额/防限速基线计算。
3. **CLI 钩子延迟与只读安全性测试**：
   ```powershell
   cargo build --release -p quota-cli
   # 实测 statusline 管道输入冷启动耗时应 < 30ms（目标 ~5-10ms）
   '{"plan_tier":"Pro","quota":{"gemini-5h":{"remaining_fraction":0.85,"reset_in_seconds":7200}}}' | .\target\release\ai-quota-cli.exe statusline
   .\target\release\ai-quota-cli.exe --once --json
   ```

#### Phase 2 & 3（前端 + Tauri 桌面打包）
1. **前端类型检查、代码规范与构建**：
   ```powershell
   Push-Location ui
   npm run typecheck
   npm run lint
   npm run build
   Pop-Location
   ```
2. **Tauri 2 桌面端编译与打包验证**：
   ```powershell
   cargo check --workspace
   cargo test --workspace
   npx --prefix ui tauri build --debug
   ```
3. **可选本地只读 WebUI 集成测试**：
   - 单元测试中绑定随机 `127.0.0.1:0` 端口启动 `web_server`，验证 `GET /api/v1/snapshot` 返回合法 JSON、`GET /api/v1/events` 可正常建立 SSE 流、非 `GET` 方法均返回 `405 Method Not Allowed`。

### Manual Verification

1. **零风控只读确认**：打开任务管理器/资源监视器确认进程在未点击“检查价格更新”时零外网连接；确认 `~/.codex/logs_2.sqlite` 处于 Codex 运行状态下仍无锁冲突。
2. **真实本地数据核对**。分别将 Antigravity 和 Codex 原统计工具的结果与 AI Quota 对照，确认 5h/周剩余百分比、主模型输入 Token、缓存命中率、TPS 与周 API 等价金额一致。
3. **悬浮胶囊交互**：拖拽胶囊贴屏幕右侧边缘验证自动吸边与悬停滑出；切全屏播放视频/演示验证胶囊自动隐身；在托盘右键切换显示/隐藏胶囊。
4. **Popover 4 大决策核查**：通过 `Alt+Shift+Q` 与点击胶囊呼出毛玻璃弹窗，确认无需折叠即可一眼看到时间规划、容量摸底（反推满周可用 Token）、防降额基线对比与防限速 TPS 折线；点击桌面空白处确认自动无痕收起。
5. **大盘与可选浏览器访问**：点击 `↗` 打开大盘核验防降额历周图、防限速时序图与可视化改价；在设置中临时开启本地 WebUI 并在浏览器访问 `http://127.0.0.1:<port>` 验证同款只读大盘与实时刷新。
6. **Windows 通知验证**：临时将低额度测试阈值调高（如 `95%`）触发一次系统 Toast，验证同一重置周期内不重复弹出。

---

## Cross-Agent Execution Handoff Checklist

每完成一项请将 `[ ]` 更新为 `[x]` 并记录对应验收命令结果，便于 Antigravity 与 Codex 无缝接力：

- [x] **Phase 1.1**: 初始化 Workspace (`Cargo.toml`) 与统一 `config/pricing.default.toml`
- [x] **Phase 1.2**: 实现 `quota-core` 数据模型 (`model.rs`)、配置 (`config.rs`) 与 SQLite 账本 (`ledger.rs`)
- [x] **Phase 1.3**: 实现统一历史定价引擎 (`pricing.rs`) 并通过全部 Gemini / Claude / GPT-5.6~6.2 单价测试
- [x] **Phase 1.4**: 实现 `providers/antigravity.rs`（增量扫描 + `statusLine`）与 `providers/codex.rs`（增量 rollout + `logs_2.sqlite` 只读）
- [x] **Phase 1.5**: 实现 `forecast.rs`（耗尽预测 + 容量摸底 + 防降额 + 防限速）、`aggregator.rs`、`watcher.rs`、`alerts.rs`
- [x] **Phase 1.6**: 实现独立 `quota-cli`（`statusline` / `setup-statusline` / `--once` / `--json`）并完成双旧项目数值对拍测试
- [x] **Phase 2.1**: 初始化 Tauri 2 (`quota-desktop`) 与 React 19 + Tailwind v4 (`ui/`) 工程与统一 `transport` 层
- [x] **Phase 2.2**: 实现系统托盘、全局热键、Windows 毛玻璃、全屏避让、多屏边界校正与原生 Toast 通知
- [x] **Phase 2.3**: 实现 `PillApp`（悬浮迷你胶囊）与 `PopoverApp`（4 大决策模块首屏毛玻璃快查窗）
- [x] **Phase 3.1**: 实现 `DashboardApp`（总览、防降额雷达图、防限速 TPS 时序图、热力图、可视化价格与设置中心）
- [x] **Phase 3.2**: 实现可选 `127.0.0.1` 本地只读 Axum HTTP + SSE 服务并完成全量自动与手工验收
