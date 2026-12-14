import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import type {
  AppConfig,
  DashboardViewModel,
  EffectivePricingRow,
  PillSnapshot,
  PricingDiffReport,
  PricingRateTuple,
  ProviderId,
  SessionRequestsPage,
  WebServerStatus,
  WindowCacheConfig,
} from "../types/quota";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function fetchDashboardSnapshot(): Promise<DashboardViewModel> {
  if (isTauriRuntime()) {
    return invoke<DashboardViewModel>("get_dashboard_snapshot");
  }
  const resp = await fetch("/api/v1/snapshot");
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return (await resp.json()) as DashboardViewModel;
}

export async function fetchSessionRequests(
  provider: ProviderId,
  sessionId: string,
  before: string | null,
  signal: AbortSignal,
): Promise<SessionRequestsPage> {
  if (isTauriRuntime()) {
    return invoke<SessionRequestsPage>("get_session_requests", { query: { provider, sessionId, before } });
  }
  const query = new URLSearchParams({ provider, sessionId });
  if (before !== null) query.set("before", before);
  const resp = await fetch("/api/v1/session-requests?" + query, { signal });
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return (await resp.json()) as SessionRequestsPage;
}

export async function fetchPillSnapshot(): Promise<PillSnapshot> {
  if (isTauriRuntime()) {
    return invoke<PillSnapshot>("get_pill_snapshot");
  }
  const resp = await fetch("/api/v1/pill");
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return (await resp.json()) as PillSnapshot;
}

function subscribeLocal<T>(
  event: string,
  onUpdate: (payload: T) => void,
  onReady?: () => void,
): () => void {
  let active = true;
  let unlisten: (() => void) | undefined;
  void getCurrentWebviewWindow().listen<T>(event, ({ payload }) => {
    if (active) onUpdate(payload);
  }).then((dispose) => {
    if (active) {
      unlisten = dispose;
      onReady?.();
    } else {
      dispose();
    }
  }).catch((err: unknown) => {
    if (active) console.error("无法监听桌面更新", event, err);
  });
  return () => {
    active = false;
    unlisten?.();
  };
}

export function subscribeDashboard(
  onUpdate: (vm: DashboardViewModel) => void,
  onReady?: () => void,
  onError?: (message: string) => void,
): () => void {
  if (isTauriRuntime()) {
    return subscribeLocal("quota:dashboard-updated", onUpdate, onReady);
  }
  const es = new EventSource("/api/v1/events");
  es.onerror = () => onError?.("与本地 WebUI 的连接已断开，正在重连");
  const handler = (ev: MessageEvent<string>) => {
    try {
      onUpdate(JSON.parse(ev.data) as DashboardViewModel);
    } catch {
      onError?.("无法读取本地实时快照");
    }
  };
  es.addEventListener("dashboard", handler);
  return () => {
    es.removeEventListener("dashboard", handler);
    es.onerror = null;
    es.close();
  };
}

export function subscribePill(
  onUpdate: (pill: PillSnapshot) => void,
  onReady?: () => void,
): () => void {
  return isTauriRuntime() ? subscribeLocal("quota:pill-updated", onUpdate, onReady) : () => {};
}

export function subscribeConfig(onUpdate: () => void, onReady?: () => void): () => void {
  return isTauriRuntime() ? subscribeLocal("quota:config-updated", onUpdate, onReady) : () => {};
}

export function subscribeWindowVisibility(onUpdate: (visible: boolean) => void): () => void {
  if (!isTauriRuntime()) {
    const check = () => onUpdate(!document.hidden);
    document.addEventListener("visibilitychange", check);
    check();
    return () => document.removeEventListener("visibilitychange", check);
  }
  let active = true;
  let received = false;
  const read = () => {
    void getCurrentWindow().isVisible().then((visible) => {
      if (active && !received) onUpdate(visible);
    }).catch(() => {});
  };
  const cleanup = subscribeLocal<boolean>("quota:window-visibility", (visible) => {
    received = true;
    onUpdate(visible);
  }, read);
  read();
  return () => {
    active = false;
    cleanup();
  };
}

export async function forceRefresh(): Promise<DashboardViewModel> {
  if (isTauriRuntime()) {
    return invoke<DashboardViewModel>("force_refresh");
  }
  return fetchDashboardSnapshot();
}

export async function fetchWindowCache(signal: AbortSignal): Promise<WindowCacheConfig> {
  const resp = await fetch("/api/v1/window-cache", { signal });
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return (await resp.json()) as WindowCacheConfig;
}

export async function getConfig(): Promise<AppConfig> {
  return invoke<AppConfig>("get_config");
}

export async function getDesktopPreferences(): Promise<AppConfig["desktop"]> {
  return invoke<AppConfig["desktop"]>("get_desktop_preferences");
}

export async function saveConfig(baseConfig: AppConfig, newConfig: AppConfig): Promise<DashboardViewModel> {
  return invoke<DashboardViewModel>("save_config", { baseConfig, newConfig });
}

export async function getEffectivePricing(): Promise<EffectivePricingRow[]> {
  return invoke<EffectivePricingRow[]>("get_effective_pricing");
}

export async function savePricingOverride(
  modelId: string,
  priceOverride: Pick<PricingRateTuple, "inputPerM" | "cacheReadPerM" | "outputPerM">,
): Promise<DashboardViewModel> {
  return invoke<DashboardViewModel>("save_pricing_override", { modelId, priceOverride });
}

export async function deletePricingOverride(modelId: string): Promise<DashboardViewModel> {
  return invoke<DashboardViewModel>("delete_pricing_override", { modelId });
}

export async function previewOfficialPricingUpdate(): Promise<PricingDiffReport> {
  return invoke<PricingDiffReport>("preview_official_pricing_update");
}

export async function applyPricingUpdate(proposedToml: string, fileVersion: string): Promise<DashboardViewModel> {
  return invoke<DashboardViewModel>("apply_pricing_update", { proposedToml, fileVersion });
}

export async function setupAgyStatusline(uninstall: boolean): Promise<string> {
  return invoke<string>("setup_agy_statusline", { uninstall });
}

export async function togglePopover({ keyboard = false, pointerType }: { keyboard?: boolean; pointerType?: string } = {}): Promise<void> {
  if (isTauriRuntime()) await invoke("toggle_popover", { keyboard, pointerType });
}

export async function focusPopover(): Promise<void> {
  if (isTauriRuntime()) await invoke("focus_popover");
}

export async function hidePopover(): Promise<void> {
  if (isTauriRuntime()) await invoke("hide_popover");
}

export async function resizePopover(contentHeight: number): Promise<void> {
  if (isTauriRuntime()) await invoke("resize_popover", { contentHeight });
}

export async function openDashboard(): Promise<void> {
  if (isTauriRuntime()) await invoke("open_dashboard");
}

export async function togglePill(visible: boolean): Promise<void> {
  if (isTauriRuntime()) await invoke("toggle_pill", { visible });
}

export async function setPillHovered(hovered: boolean, allowPreview = true): Promise<void> {
  if (isTauriRuntime()) await invoke("set_pill_hovered", { hovered, allowPreview });
}

export async function setPopoverHovered(hovered: boolean): Promise<void> {
  if (isTauriRuntime()) await invoke("set_popover_hovered", { hovered });
}

export async function showPillMenu(): Promise<void> {
  if (isTauriRuntime()) await invoke("show_pill_menu");
}

export type PillDragUpdate =
  | { phase: "native" }
  | { phase: "move"; dx: number; dy: number }
  | { phase: "finish" };

export async function updatePillDrag(update: PillDragUpdate): Promise<void> {
  await invoke("update_pill_drag", { update });
}

export async function getWebServerStatus(): Promise<WebServerStatus> {
  return invoke<WebServerStatus>("get_web_server_status");
}

export async function toggleWebServer(enabled: boolean, port: number): Promise<WebServerStatus> {
  return invoke<WebServerStatus>("toggle_web_server", { enabled, port });
}

export async function openExternalUrl(url: string): Promise<void> {
  const target = new URL(url);
  if (!["http:", "https:"].includes(target.protocol) || !target.hostname || target.username || target.password) {
    throw new Error("仅允许打开不含凭证的 HTTP(S) 地址");
  }
  if (isTauriRuntime()) {
    await invoke("open_external_url", { url: target.href });
  } else {
    window.open(target.href, "_blank", "noopener,noreferrer");
  }
}
