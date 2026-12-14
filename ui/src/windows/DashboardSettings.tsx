import { Fragment, useCallback, useEffect, useRef, useState } from "react";
import { Bell, CheckCircle2, ExternalLink, Globe, RefreshCw, Sliders, Trash2 } from "lucide-react";
import { ProviderLogo } from "../components/ProviderLogo";
import type { AppConfig, CurrencyMode, DashboardViewModel, EffectivePricingRow, PricingDiffReport, PricingRateTuple, ProviderView, WebServerStatus, WindowCacheConfig } from "../types/quota";
import {
  applyPricingUpdate,
  deletePricingOverride,
  fetchWindowCache,
  getConfig,
  getEffectivePricing,
  getWebServerStatus,
  openExternalUrl,
  previewOfficialPricingUpdate,
  saveConfig,
  savePricingOverride,
  setupAgyStatusline,
  subscribeConfig,
} from "../transport/client";
import { formatRelativeAge, pricingFields } from "../utils/format";

type Notice = { text: string; error?: boolean };

const inputClass = "w-full rounded-lg border border-quota-border bg-quota-input px-3 py-1.5 text-sm text-quota-primary placeholder:text-quota-muted focus:border-quota-agy focus:outline-none";
const selectClass = "w-full rounded-lg border border-quota-border bg-quota-select px-3 py-1.5 text-sm text-quota-primary focus:border-quota-agy focus:outline-none";

function formatCacheDelay(seconds: number) {
  if (seconds === -1) return "永不释放";
  if (seconds === 0) return "立即释放";
  return seconds < 60 ? `${seconds} 秒` : `${seconds / 60} 分钟`;
}

function BrowserSettings({ refreshCount }: { refreshCount: number }) {
  const [cache, setCache] = useState<WindowCacheConfig | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let request: AbortController | undefined;
    const load = () => {
      request?.abort();
      request = new AbortController();
      const { signal } = request;
      void fetchWindowCache(signal).then((value) => {
        if (signal.aborted) return;
        setCache(value);
        setFailed(false);
      }).catch(() => {
        if (!signal.aborted) setFailed(true);
      });
    };
    load();
    window.addEventListener("focus", load);
    return () => {
      request?.abort();
      window.removeEventListener("focus", load);
    };
  }, [refreshCount]);

  return (
    <section className="glass-card space-y-3 rounded-xl p-5 text-sm text-quota-secondary">
      <h2 className="text-base font-semibold text-quota-primary">窗口内存管理</h2>
      {failed ? <p>暂时无法读取桌面设置，请刷新重试。</p> : cache ? (
        <dl className="grid gap-3 sm:grid-cols-2">
          <div>
            <dt>主面板延迟释放</dt>
            <dd className="mt-1 font-medium text-quota-primary">{formatCacheDelay(cache.panelSeconds)}</dd>
          </div>
          <div>
            <dt>快查延迟释放</dt>
            <dd className="mt-1 font-medium text-quota-primary">{formatCacheDelay(cache.popoverSeconds)}</dd>
          </div>
        </dl>
      ) : <p>正在读取桌面设置…</p>}
      <p>当前为浏览器只读模式。请在 AI Quota 桌面端的「价格表与设置」中修改配置或覆盖模型价格。</p>
    </section>
  );
}

export function DashboardSettings({
  isDesktop,
  visible,
  pricingRevision,
  refreshCount,
  agyProvider,
  setVm,
  notice,
  setNotice,
}: {
  isDesktop: boolean;
  visible: boolean;
  pricingRevision?: number;
  refreshCount: number;
  agyProvider: ProviderView | undefined;
  setVm: (vm: DashboardViewModel) => void;
  notice: Notice | null;
  setNotice: (notice: Notice | null) => void;
}) {
  const [latestConfig, setLatestConfig] = useState<AppConfig | null>(null);
  const [editor, setEditor] = useState<{ base: AppConfig; draft: AppConfig } | null>(null);
  const cfg = editor?.draft ?? null;
  const setCfg = (draft: AppConfig) => setEditor((current) => current && { ...current, draft });
  const [savingConfig, setSavingConfig] = useState(false);
  const metaRequest = useRef(0);
  const [pricingRows, setPricingRows] = useState<EffectivePricingRow[]>([]);
  const [webStatus, setWebStatus] = useState<WebServerStatus | null>(null);
  // Official pricing diff modal state
  const [checkingPricing, setCheckingPricing] = useState(false);
  const [applyingPricing, setApplyingPricing] = useState(false);
  const [diffReport, setDiffReport] = useState<PricingDiffReport | null>(null);
  const addedPricingCount = diffReport?.entries.filter((entry) => entry.status === "added").length ?? 0;
  const sortedDiffEntries = diffReport
    ? [...diffReport.entries].sort((a, b) => diffStatusRank(a.status) - diffStatusRank(b.status))
    : [];

  // Inline price override form
  const [editModelId, setEditModelId] = useState("");
  const [editInput, setEditInput] = useState("");
  const [editCacheRead, setEditCacheRead] = useState("");
  const [editOutput, setEditOutput] = useState("");

  const loadMeta = useCallback(async () => {
    if (!isDesktop) return;
    const request = ++metaRequest.current;
    try {
      const [c, p, ws] = await Promise.all([
        getConfig(),
        getEffectivePricing(),
        getWebServerStatus(),
      ]);
      if (request !== metaRequest.current) return;
      setLatestConfig(c);
      setEditor((current) => {
        if (!current || JSON.stringify(current.base) === JSON.stringify(current.draft)) {
          return { base: c, draft: c };
        }
        if (current.base.desktop.theme === current.draft.desktop.theme
          && current.base.desktop.theme !== c.desktop.theme) {
          return {
            base: { ...current.base, desktop: { ...current.base.desktop, theme: c.desktop.theme } },
            draft: { ...current.draft, desktop: { ...current.draft.desktop, theme: c.desktop.theme } },
          };
        }
        return current;
      });
      setPricingRows(p);
      setWebStatus(ws);
    } catch (err) {
      if (request === metaRequest.current) setNotice({ text: `读取桌面设置失败: ${String(err)}`, error: true });
    }
  }, [isDesktop, setNotice]);

  useEffect(() => {
    if (!visible || !isDesktop) return;
    const load = () => void loadMeta();
    const unsubscribe = subscribeConfig(load, load);
    load();
    return () => { metaRequest.current++; unsubscribe(); };
  }, [isDesktop, loadMeta, visible, pricingRevision, refreshCount]);

  const handleSaveConfig = async () => {
    if (!isDesktop || !editor || savingConfig) return;
    const { base, draft } = editor;
    if (!Number.isInteger(draft.webServer.port) || draft.webServer.port < 1 || draft.webServer.port > 65535) {
      setNotice({ text: "WebUI 端口必须在 1 至 65535 之间", error: true });
      return;
    }
    if ([draft.antigravity, draft.codex].some((plan) => plan.plan === "custom"
      && (plan.customMonthlyUsd === null || !Number.isFinite(plan.customMonthlyUsd) || plan.customMonthlyUsd < 0))) {
      setNotice({ text: "请为自定义套餐填写非负月费", error: true });
      return;
    }
    setSavingConfig(true);
    setNotice(null);
    try {
      const nextVm = await saveConfig(base, draft);
      setEditor({ base: draft, draft });
      setVm(nextVm);
      await loadMeta();
      setNotice({ text: "配置已保存并生效" });
    } catch (err) {
      setNotice({ text: String(err), error: true });
    } finally {
      setSavingConfig(false);
    }
  };

  const handlePreviewPricing = async () => {
    if (!isDesktop) return;
    setCheckingPricing(true);
    setNotice(null);
    try {
      const report = await previewOfficialPricingUpdate();
      setDiffReport(report);
    } catch (err) {
      setNotice({ text: `检查官方价格失败: ${String(err)}`, error: true });
    } finally {
      setCheckingPricing(false);
    }
  };

  const handleApplyPricing = async () => {
    if (!diffReport?.proposedToml || !diffReport.fileVersion || applyingPricing) return;
    setApplyingPricing(true);
    setNotice(null);
    try {
      const nextVm = await applyPricingUpdate(diffReport.proposedToml, diffReport.fileVersion);
      setVm(nextVm);
      setDiffReport(null);
      await loadMeta();
      setNotice({ text: "已应用官方价格更新并重算本周期估值" });
    } catch (err) {
      setNotice({ text: `应用价格更新失败: ${String(err)}`, error: true });
    } finally {
      setApplyingPricing(false);
    }
  };

  const handleSaveOverride = async (e: React.FormEvent) => {
    e.preventDefault();
    const inp = Number(editInput);
    const cr = Number(editCacheRead);
    const out = Number(editOutput);
    if (!editModelId.trim() || [editInput, editCacheRead, editOutput].some((field) => !field.trim())
      || [inp, cr, out].some((rate) => !Number.isFinite(rate) || rate < 0 || rate >= 1000)) {
      setNotice({ text: "请填写模型 ID 和 0 至 1000（不含 1000）之间的单价", error: true });
      return;
    }
    try {
      const nextVm = await savePricingOverride(editModelId.trim(), {
        inputPerM: inp,
        cacheReadPerM: cr,
        outputPerM: out,
      });
      setVm(nextVm);
      setEditModelId("");
      setEditInput("");
      setEditCacheRead("");
      setEditOutput("");
      await loadMeta();
      setNotice({ text: "自定义模型单价已保存" });
    } catch (err) {
      setNotice({ text: `保存单价失败: ${String(err)}`, error: true });
    }
  };

  const handleOpenUrl = (url: string) => {
    void openExternalUrl(url).catch((err: unknown) => setNotice({ text: String(err), error: true }));
  };

  const handleStatusline = async (uninstall: boolean) => {
    try {
      setNotice({ text: await setupAgyStatusline(uninstall) });
    } catch (err) {
      setNotice({ text: String(err), error: true });
    }
  };

  const handleRemoveOverride = async (id: string) => {
    try {
      setVm(await deletePricingOverride(id));
      await loadMeta();
      setNotice({ text: "已移除本地单价覆盖" });
    } catch (err) {
      setNotice({ text: `移除单价覆盖失败: ${String(err)}`, error: true });
    }
  };

  return (
    <>
      {visible && (
        <>
          {!isDesktop ? (
            <BrowserSettings refreshCount={refreshCount} />
          ) : (
            cfg && (
              <div className="space-y-6">
                {/* General & Subscription & StatusLine & Local WebUI */}
                <fieldset disabled={savingConfig} className="grid min-w-0 grid-cols-2 gap-4">
                  <div className="glass-card rounded-xl p-5 space-y-4">
                    <h2 className="flex items-center gap-2 text-base font-semibold text-quota-primary">
                      <Sliders className="h-4 w-4 text-quota-agy" />
                      <span>汇率、订阅套餐与悬浮胶囊</span>
                    </h2>
                    <div className="grid grid-cols-2 gap-3 text-sm">
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">USD → CNY 汇率</span>
                        <input
                          type="number"
                          step="0.01"
                          value={cfg.usdToCny || ""}
                          onChange={(e) =>
                            setCfg({ ...cfg, usdToCny: Number(e.target.value) })
                          }
                          className={`num-tabular ${inputClass}`}
                        />
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">全局呼出热键</span>
                        <input
                          type="text"
                          value={cfg.desktop.globalHotkey}
                          onChange={(e) =>
                            setCfg({
                              ...cfg,
                              desktop: { ...cfg.desktop, globalHotkey: e.target.value },
                            })
                          }
                          className={`num-tabular ${inputClass}`}
                        />
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">默认币种</span>
                        <select
                          value={cfg.currency}
                          onChange={(e) => setCfg({ ...cfg, currency: e.target.value as CurrencyMode })}
                          className={selectClass}
                        >
                          <option value="both">美元和人民币</option>
                          <option value="usd">美元</option>
                          <option value="cny">人民币</option>
                        </select>
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">界面主题</span>
                        <select
                          value={cfg.desktop.theme}
                          onChange={(e) => setCfg({ ...cfg, desktop: { ...cfg.desktop, theme: e.target.value } })}
                          className={selectClass}
                        >
                          <option value="dark">深色</option>
                          <option value="light">浅色</option>
                          <option value="system">跟随系统</option>
                        </select>
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">悬浮胶囊模式</span>
                        <select
                          value={cfg.desktop.pillMode}
                          onChange={(e) => setCfg({ ...cfg, desktop: { ...cfg.desktop, pillMode: e.target.value } })}
                          className={selectClass}
                        >
                          <option value="quota">额度</option>
                          <option value="quota-tps">额度 + TPS / 倒计时</option>
                        </select>
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">胶囊空闲不透明度</span>
                        <input
                          type="number" step="0.05" min="0" max="1" value={cfg.desktop.pillIdleOpacity}
                          onChange={(e) => {
                            if (Number.isFinite(e.target.valueAsNumber)) {
                              const pillIdleOpacity = Math.max(0, Math.min(1, e.target.valueAsNumber));
                              setCfg({ ...cfg, desktop: { ...cfg.desktop, pillIdleOpacity } });
                            }
                          }}
                          className={`num-tabular ${inputClass}`}
                        />
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">Antigravity 套餐</span>
                        <select
                          value={cfg.antigravity.plan}
                          onChange={(e) =>
                            setCfg({
                              ...cfg,
                              antigravity: { ...cfg.antigravity, plan: e.target.value },
                            })
                          }
                          className={selectClass}
                        >
                          <option value="pro">Pro ($19.99/月)</option>
                          <option value="ultra">Ultra ($249.99/月)</option>
                          <option value="plus">Plus ($9.99/月)</option>
                          <option value="free">Free ($0)</option>
                          <option value="custom">自定义</option>
                        </select>
                      </label>
                      <label className="space-y-1">
                        <span className="text-[13px] text-quota-secondary">Codex 套餐</span>
                        <select
                          value={cfg.codex.plan}
                          onChange={(e) =>
                            setCfg({
                              ...cfg,
                              codex: { ...cfg.codex, plan: e.target.value },
                            })
                          }
                          className={selectClass}
                        >
                          <option value="plus">Plus ($20/月)</option>
                          <option value="pro">Pro ($200/月)</option>
                          <option value="team">Team ($25/月)</option>
                          <option value="free">Free ($0)</option>
                          <option value="custom">自定义</option>
                        </select>
                      </label>
                      {(["antigravity", "codex"] as const).map((provider) => cfg[provider].plan === "custom" && (
                        <label key={provider} className="min-w-0 space-y-1">
                          <span className="text-[13px] text-quota-secondary">{provider === "codex" ? "Codex" : "Antigravity"} 月费（USD）</span>
                          <input type="number" min={0} step="any" value={cfg[provider].customMonthlyUsd ?? ""}
                            onChange={(event) => setCfg({
                              ...cfg,
                              [provider]: { ...cfg[provider], customMonthlyUsd: Number.isFinite(event.target.valueAsNumber) ? event.target.valueAsNumber : null },
                            })}
                            className={`num-tabular ${inputClass}`} />
                        </label>
                      ))}
                    </div>

                    <div className="space-y-2.5 pt-2 text-sm">
                      <ToggleRow
                        label="胶囊贴边时自动收起"
                        checked={cfg.desktop.pillAutoDock}
                        onChange={(v) => setCfg({ ...cfg, desktop: { ...cfg.desktop, pillAutoDock: v } })}
                      />
                      <ToggleRow
                        label="鼠标悬停时打开快查弹窗"
                        checked={cfg.desktop.pillHoverPopover}
                        onChange={(v) => setCfg({ ...cfg, desktop: { ...cfg.desktop, pillHoverPopover: v } })}
                      />
                      <ToggleRow
                        label="显示桌面悬浮迷你胶囊"
                        checked={cfg.desktop.showPill}
                        onChange={(v) =>
                          setCfg({ ...cfg, desktop: { ...cfg.desktop, showPill: v } })
                        }
                      />
                      <ToggleRow
                        label="全屏游戏 / 视频 / 演示时自动隐藏胶囊"
                        checked={cfg.desktop.pillHideFullscreen}
                        onChange={(v) =>
                          setCfg({
                            ...cfg,
                            desktop: { ...cfg.desktop, pillHideFullscreen: v },
                          })
                        }
                      />
                      <ToggleRow
                        label="Windows 开机自动启动"
                        checked={cfg.desktop.autostart}
                        onChange={(v) =>
                          setCfg({ ...cfg, desktop: { ...cfg.desktop, autostart: v } })
                        }
                      />
                    </div>

                    <div className="grid grid-cols-2 gap-2.5 border-t border-quota-border pt-3 text-sm">
                      <label className="col-span-2 space-y-1">
                        <span className="text-[13px] text-quota-secondary">Codex 日志根目录</span>
                        <input
                          value={cfg.codex.codexHome ?? ""} placeholder="使用默认目录"
                          onChange={(e) => setCfg({ ...cfg, codex: { ...cfg.codex, codexHome: e.target.value || null } })}
                          className={inputClass}
                        />
                      </label>
                      {(["cliDir", "appDir"] as const).map((key) => (
                        <label key={key} className="min-w-0 space-y-1">
                          <span className="text-[13px] text-quota-secondary">AGY {key === "cliDir" ? "CLI" : "App"} 日志目录</span>
                          <input
                            value={cfg.antigravity[key] ?? ""} placeholder="使用默认目录"
                            onChange={(e) => setCfg({ ...cfg, antigravity: { ...cfg.antigravity, [key]: e.target.value || null } })}
                            className={inputClass}
                          />
                        </label>
                      ))}
                    </div>

                    <div className="flex gap-2">
                      <button type="button" onClick={() => void handleSaveConfig()}
                        className="flex-1 rounded-lg border border-quota-agy-border bg-quota-agy-soft px-3 py-2 text-sm font-medium text-quota-agy-text hover:bg-quota-agy-hover cursor-pointer transition-colors">
                        {savingConfig ? "正在保存…" : "保存设置并应用"}
                      </button>
                      {latestConfig && editor && JSON.stringify(editor.draft) !== JSON.stringify(editor.base) && (
                        <button type="button" onClick={() => { setEditor({ base: latestConfig, draft: latestConfig }); setNotice(null); }}
                          className="rounded-lg border border-quota-border bg-quota-surface px-3 py-2 text-sm text-quota-primary hover:bg-quota-hover cursor-pointer transition-colors">
                          放弃草稿
                        </button>
                      )}
                    </div>
                  </div>

                  {/* Alerts, StatusLine Bridge & Optional Local WebUI */}
                  <div className="glass-card rounded-xl p-5 space-y-5">
                    <div className="space-y-3">
                      <h2 className="flex items-center gap-2 text-base font-semibold text-quota-primary">
                        <Bell className="h-4 w-4 text-quota-warn" />
                        <span>Windows 系统提醒（每重置周期去重）</span>
                      </h2>
                      <div className="space-y-2.5 text-sm">
                        <ToggleRow
                          label="启用低额度与耗尽通知提醒"
                          checked={cfg.alerts.enabled}
                          onChange={(v) =>
                            setCfg({ ...cfg, alerts: { ...cfg.alerts, enabled: v } })
                          }
                        />
                        <div className="flex items-center justify-between">
                          <span className="text-quota-secondary">低额度提醒阈值 (%)</span>
                          <input
                            type="number"
                            min={0}
                            max={100}
                            value={cfg.alerts.lowQuotaThresholdPct}
                            onChange={(e) =>
                              setCfg({
                                ...cfg,
                                alerts: {
                                  ...cfg.alerts,
                                  lowQuotaThresholdPct: Number.isFinite(e.target.valueAsNumber)
                                    ? Math.max(0, Math.min(100, e.target.valueAsNumber))
                                    : 15,
                                },
                              })
                            }
                            className="num-tabular w-24 rounded-lg border border-quota-border bg-quota-input px-2.5 py-1 text-right text-sm text-quota-primary focus:border-quota-agy focus:outline-none"
                          />
                        </div>
                        <ToggleRow
                          label="提前耗尽提醒"
                          checked={cfg.alerts.notifyEarlyExhaustion}
                          onChange={(v) => setCfg({ ...cfg, alerts: { ...cfg.alerts, notifyEarlyExhaustion: v } })}
                        />
                        <ToggleRow
                          label="疑似持续限速提醒（30 分钟冷却）"
                          checked={cfg.alerts.notifyThrottle}
                          onChange={(v) =>
                            setCfg({
                              ...cfg,
                              alerts: { ...cfg.alerts, notifyThrottle: v },
                            })
                          }
                        />
                      </div>
                    </div>

                    <div className="border-t border-quota-border pt-4 space-y-2.5">
                      <h3 className="flex items-center gap-2 text-sm font-semibold text-quota-primary">
                        <ProviderLogo provider="antigravity" size={20} />
                        <span>Antigravity 官方 statusLine 实时桥接</span>
                      </h3>
                      <StatuslineState provider={agyProvider} />
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          onClick={() => void handleStatusline(false)}
                          className="rounded-lg border border-quota-cdx-border bg-quota-cdx-soft px-3.5 py-1.5 text-sm font-medium text-quota-cdx-text hover:bg-quota-cdx-hover cursor-pointer transition-colors"
                        >
                          一键配置 statusLine
                        </button>
                        <button
                          type="button"
                          onClick={() => void handleStatusline(true)}
                          className="rounded-lg border border-quota-border bg-quota-surface px-3.5 py-1.5 text-sm text-quota-primary hover:bg-quota-hover cursor-pointer transition-colors"
                        >
                          卸载桥接
                        </button>
                      </div>
                    </div>

                    <div className="border-t border-quota-border pt-4 space-y-2.5">
                      <h3 className="flex items-center gap-2 text-sm font-semibold text-quota-primary">
                        <Globe className="h-4 w-4 text-quota-info" />
                        <span>本地只读浏览器大盘 (仅绑定 127.0.0.1)</span>
                      </h3>
                      <div className="text-sm">
                        <ToggleRow label="启用本地 WebUI" checked={cfg.webServer.enabled}
                          onChange={(enabled) => setCfg({ ...cfg, webServer: { ...cfg.webServer, enabled } })} />
                      </div>
                      <div className="flex items-center gap-2.5 text-sm">
                        <input
                          type="number"
                          aria-label="WebUI 端口"
                          min={1} max={65535} step={1}
                          value={cfg.webServer.port || ""}
                          onChange={(e) =>
                            setCfg({
                              ...cfg,
                              webServer: {
                                ...cfg.webServer,
                                port: Number(e.target.value),
                              },
                            })
                          }
                          className="num-tabular w-28 rounded-lg border border-quota-border bg-quota-input px-2.5 py-1 text-sm text-quota-primary focus:border-quota-agy focus:outline-none"
                        />
                        <span className="text-quota-secondary">{webStatus?.running ? "运行中" : "已停止"}</span>
                        {webStatus?.running && webStatus.url && (
                          <button
                            type="button"
                            onClick={() => handleOpenUrl(webStatus.url!)}
                            className="inline-flex items-center gap-1 text-quota-info hover:underline cursor-pointer"
                          >
                            <span>{webStatus.url}</span>
                            <ExternalLink className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </div>
                    </div>
                  </div>
                </fieldset>

                {/* Visual Pricing Catalog + Official Page Diff Check + Override Editor */}
                <div className="glass-card rounded-xl p-5 space-y-4">
                  <div className="flex items-center justify-between gap-4">
                    <div>
                      <h2 className="text-base font-semibold text-quota-primary">
                        生效模型单价表（USD / 1M Tokens）
                      </h2>
                      <p className="mt-0.5 text-[13px] text-quota-secondary">
                        手动检查公开价格，确认差异后应用
                      </p>
                    </div>
                    <button
                      type="button"
                      disabled={checkingPricing}
                      onClick={() => void handlePreviewPricing()}
                      className="inline-flex items-center gap-1.5 rounded-lg border border-quota-agy-border bg-quota-agy-soft px-4 py-2 text-sm font-medium text-quota-agy-text hover:bg-quota-agy-hover disabled:opacity-50 cursor-pointer transition-colors"
                    >
                      <RefreshCw
                        className={`h-4 w-4 ${checkingPricing ? "animate-spin" : ""}`}
                      />
                      <span>
                        {checkingPricing ? "正在读取官方价格页..." : "检查官方价格更新"}
                      </span>
                    </button>
                  </div>

                  {/* Quick Override Form */}
                  <form
                    onSubmit={(e) => void handleSaveOverride(e)}
                    className="grid grid-cols-5 gap-2.5 rounded-lg border border-quota-border bg-quota-surface p-3 text-sm"
                  >
                    <input
                      type="text"
                      required
                      value={editModelId}
                      onChange={(e) => setEditModelId(e.target.value)}
                      placeholder="模型 ID (如 gemini-4-neon)"
                      className={inputClass}
                    />
                    <input
                      type="number"
                      min={0} step="any" required
                      value={editInput}
                      onChange={(e) => setEditInput(e.target.value)}
                      placeholder="输入 $/1M"
                      className={`num-tabular ${inputClass}`}
                    />
                    <input
                      type="number"
                      min={0} step="any" required
                      value={editCacheRead}
                      onChange={(e) => setEditCacheRead(e.target.value)}
                      placeholder="缓存读 $/1M"
                      className={`num-tabular ${inputClass}`}
                    />
                    <input
                      type="number"
                      min={0} step="any" required
                      value={editOutput}
                      onChange={(e) => setEditOutput(e.target.value)}
                      placeholder="输出 $/1M"
                      className={`num-tabular ${inputClass}`}
                    />
                    <button
                      type="submit"
                      className="rounded-lg border border-quota-cdx-border bg-quota-cdx-soft text-quota-cdx-text hover:bg-quota-cdx-hover cursor-pointer font-medium transition-colors"
                    >
                      保存自定义覆盖
                    </button>
                  </form>

                  <div className="max-h-72 overflow-y-auto">
                    <table className="w-full text-left text-sm">
                      <thead className="sticky top-0 bg-quota-elevated border-b border-quota-border text-xs text-quota-secondary">
                        <tr>
                          <th className="py-2.5 px-2">模型</th>
                          <th className="py-2.5">厂商 / 来源</th>
                          <th className="py-2.5 text-right">输入</th>
                          <th className="py-2.5 text-right">缓存读</th>
                          <th className="py-2.5 text-right">缓存写</th>
                          <th className="py-2.5 text-right">输出</th>
                          <th className="py-2.5 text-right">操作</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-quota-border num-tabular">
                        {pricingRows.map((r) => (
                          <tr key={r.modelId} className="hover:bg-quota-surface">
                            <td className="py-2 px-2 font-sans">
                              <span className="font-medium text-quota-primary">
                                {r.displayName}
                              </span>
                              <span className="ml-1.5 text-xs text-quota-muted">
                                {r.modelId}
                              </span>
                            </td>
                            <td className="py-2 font-sans text-[13px] text-quota-secondary">
                              {r.vendor} ·{" "}
                              <span
                                className={
                                  (r.source === "override" || r.source === "override-file")
                                    ? "text-quota-warn"
                                    : r.source === "fetched"
                                      ? "text-quota-info"
                                      : "text-quota-secondary"
                                }
                              >
                                {r.source}
                              </span>
                            </td>
                            <td className="py-2 text-right">${r.inputPerM.toFixed(3)}</td>
                            <td className="py-2 text-right">${r.cacheReadPerM.toFixed(3)}</td>
                            <td className="py-2 text-right">
                              ${r.cacheWritePerM.toFixed(3)}
                            </td>
                            <td className="py-2 text-right">${r.outputPerM.toFixed(3)}</td>
                            <td className="py-2 text-right font-sans">
                              <button
                                type="button"
                                onClick={() => {
                                  setEditModelId(r.modelId);
                                  setEditInput(String(r.inputPerM));
                                  setEditCacheRead(String(r.cacheReadPerM));
                                  setEditOutput(String(r.outputPerM));
                                }}
                                className="mr-2 text-quota-agy-text hover:underline cursor-pointer"
                              >
                                编辑
                              </button>
                              {r.source === "override" && (
                                <button
                                  type="button"
                                  onClick={() => void handleRemoveOverride(r.modelId)}
                                  className="text-quota-danger hover:opacity-80 cursor-pointer"
                                  title="移除设置中的价格覆盖"
                                >
                                  <Trash2 className="inline h-4 w-4" />
                                </button>
                              )}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              </div>
            )
          )}
        </>
      )}
      {/* Official Pricing Diff Preview Modal */}
      {diffReport && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center p-6 backdrop-blur-sm"
          style={{ background: "var(--bg-modal-backdrop)" }}
        >
          <div className="glass-panel flex max-h-[82vh] w-full max-w-3xl flex-col rounded-2xl p-5 shadow-2xl text-quota-primary">
            <div className="flex items-center justify-between border-b border-quota-border pb-3">
              <div>
                <h3 className="text-base font-semibold">官方价格页 Diff 预览（确认后再应用）</h3>
                <p className="mt-0.5 text-xs text-quota-secondary">
                  单价以 USD / 百万 Token 计。本地单价覆盖仍优先生效。官网未单列缓存写入价时，按输入价的 1.25 倍估算。
                </p>
                {addedPricingCount > 0 && (
                  <p className="mt-1 text-xs text-quota-secondary">
                    发现 {addedPricingCount} 个新模型。确认后才会添加到本地价格表。
                  </p>
                )}
              </div>
              <button
                type="button"
                disabled={applyingPricing}
                onClick={() => setDiffReport(null)}
                className="rounded-md px-2.5 py-1 text-sm text-quota-secondary hover:bg-quota-hover hover:text-quota-primary disabled:opacity-40 cursor-pointer"
              >
                关闭
              </button>
            </div>

            <div className="mt-3 space-y-2 text-sm">
              {diffReport.sources.map((s) => (
                <div
                  key={`${s.vendor}-${s.url}`}
                  className="flex items-center justify-between rounded-lg border border-quota-border bg-quota-surface px-3 py-2"
                >
                  <div className="flex items-center gap-2 min-w-0">
                    <CheckCircle2
                      className={`h-4 w-4 shrink-0 ${s.ok ? "text-quota-good" : "text-quota-warn"}`}
                    />
                    <span className="font-medium">{s.vendor}</span>
                    <span className="truncate text-[13px] text-quota-secondary">
                      {s.ok ? `匹配到 ${s.parsedModels} 项` : s.error}
                    </span>
                  </div>
                  {s.url && (
                    <button
                      type="button"
                      onClick={() => handleOpenUrl(s.url)}
                      className="inline-flex items-center gap-1 text-[13px] text-quota-info hover:underline shrink-0 cursor-pointer"
                    >
                      <span>打开官网</span>
                      <ExternalLink className="h-3.5 w-3.5" />
                    </button>
                  )}
                </div>
              ))}
            </div>

            <div className="mt-3 flex-1 overflow-y-auto">
              {diffReport.entries.length === 0 ? (
                <div className="py-8 text-center text-sm text-quota-secondary">
                  未解析到可自动对比的价格条目，可点击上方“打开官网”核对后使用本地编辑覆盖。
                </div>
              ) : (
                <table className="w-full text-left text-sm">
                  <thead className="border-b border-quota-border text-xs text-quota-secondary">
                    <tr>
                      <th className="py-2">模型</th>
                      <th className="py-2 text-right">当前基础价</th>
                      <th className="py-2 text-right">抓取价</th>
                      <th className="py-2 text-right">状态</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-quota-border num-tabular">
                    {sortedDiffEntries.map((e) => (
                      <tr key={e.modelId}>
                        <td className="py-2 font-sans">
                          <span>{e.displayName}</span>
                          {e.status === "added" && (
                            <div className="break-all text-xs text-quota-secondary">
                              <span>{e.vendor}</span>
                              {e.displayName !== e.modelId && (
                                <span className="ml-1.5 font-mono">{e.modelId}</span>
                              )}
                            </div>
                          )}
                        </td>
                        <td className="py-2 text-right text-quota-secondary">
                          {e.current ? <PricingRates rates={e.current} /> : "—"}
                        </td>
                        <td className="py-2 text-right text-quota-primary">
                          <PricingRates rates={e.fetched} previous={e.current} />
                        </td>
                        <td className="py-2 text-right font-sans">
                          <span
                            className={`rounded px-2 py-0.5 text-xs ${
                              e.status === "changed"
                                ? "bg-amber-500/15 text-quota-warn"
                                : e.status === "added"
                                  ? "bg-emerald-500/15 text-quota-good"
                                  : "bg-quota-surface text-quota-secondary"
                            }`}
                          >
                            {e.status === "changed"
                              ? "有变更"
                              : e.status === "added"
                                ? "新增"
                                : "一致"}
                          </span>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </div>

            {notice?.error && <p role="alert" className="mt-2 text-sm text-quota-danger">{notice.text}</p>}
            <div className="mt-4 flex justify-end gap-2 border-t border-quota-border pt-3">
              <button
                type="button"
                disabled={applyingPricing}
                onClick={() => setDiffReport(null)}
                className="rounded-lg border border-quota-border bg-quota-surface px-4 py-1.5 text-sm text-quota-primary hover:bg-quota-hover disabled:opacity-40 cursor-pointer"
              >
                取消
              </button>
              <button
                type="button"
                disabled={!diffReport.proposedToml || !diffReport.fileVersion || applyingPricing}
                onClick={() => void handleApplyPricing()}
                className="rounded-lg border border-quota-cdx-border bg-quota-cdx-soft px-4 py-1.5 text-sm font-medium text-quota-cdx-text hover:bg-quota-cdx-hover disabled:opacity-40 cursor-pointer"
              >
                {applyingPricing ? "正在应用..." : addedPricingCount > 0 ? "确认新增并应用" : "确认应用变更"}
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}

function ToggleRow({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <label className="flex items-center justify-between gap-2 cursor-pointer">
      <span className="text-quota-primary">{label}</span>
      <input
        type="checkbox"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
        className="h-4 w-4 accent-indigo-500 cursor-pointer"
      />
    </label>
  );
}

function StatuslineState({ provider }: { provider: ProviderView | undefined }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => window.clearInterval(timer);
  }, []);
  const state = provider?.diagnostics.statuslineState;
  const snapshot = provider?.diagnostics.statuslineSnapshotAtMs;
  const status = !provider ? "正在检测" : !provider.enabled ? "Antigravity 已停用" : ({
    missing: "未配置",
    configured: "AI Quota 桥接已配置",
    disabled: "AI Quota 桥接已禁用",
    "other-hook": "已配置其他 statusLine",
    unreadable: "设置文件无法读取",
  })[state ?? "missing"];
  const age = snapshot == null ? null : Math.max(0, Math.floor((now - snapshot) / 1000));
  return (
    <p className="text-[13px] text-quota-secondary num-tabular">
      {status} · {formatRelativeAge(age)}{age !== null && age > 300 && "（旧快照）"}
    </p>
  );
}

function diffStatusRank(status: "added" | "changed" | "unchanged"): number {
  if (status === "added") return 0;
  if (status === "changed") return 1;
  return 2;
}

function formatRateValue(value: number): string {
  return String(Number(value.toFixed(6)));
}

function PricingRates({ rates, previous }: { rates: PricingRateTuple; previous?: PricingRateTuple | null }) {
  return (
    <dl className="grid grid-cols-[auto_auto] justify-end gap-x-2 gap-y-0.5 whitespace-nowrap">
      {pricingFields.map(({ key, label }) => (
        <Fragment key={key}>
          <dt className="text-quota-secondary">{label}</dt>
          <dd className={previous && Math.abs(previous[key] - rates[key]) > 1e-6 ? "font-medium text-quota-warn" : ""}>
            ${formatRateValue(rates[key])}
          </dd>
        </Fragment>
      ))}
    </dl>
  );
}
