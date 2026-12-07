import { useCallback, useEffect, useRef, useState, type MouseEvent, type PointerEvent } from "react";
import { ProviderLogo } from "../components/ProviderLogo";
import type { AppConfig, PillHealthTone, PillProviderBadge } from "../types/quota";
import {
  fetchPillSnapshot,
  isTauriRuntime,
  setPillHovered,
  showPillMenu,
  subscribePill,
  togglePopover,
  updatePillDrag,
  type PillDragUpdate,
} from "../transport/client";
import { useSnapshot, useVisibleClock } from "../transport/useQuota";
import { formatDurationShort, formatTokens, isOldTps, secondsUntil } from "../utils/format";

const tones: Record<PillHealthTone, string> = {
  good: "#22c55e",
  warning: "#f59e0b",
  danger: "#ef4444",
  stale: "#ca8a04",
  empty: "#64748b",
};
const textTones: Record<PillHealthTone, string> = {
  good: "var(--text-good)",
  warning: "var(--text-warn)",
  danger: "var(--text-danger)",
  stale: "var(--text-warn)",
  empty: "var(--text-muted)",
};

type Press = {
  id: number;
  x: number;
  y: number;
  scale: number;
  target: HTMLDivElement;
  lastOffset: { dx: number; dy: number } | null;
};

function dragScreenPoint(event: PointerEvent<HTMLDivElement>) {
  if (event.pointerType === "mouse") {
    return { x: event.screenX, y: event.screenY };
  }
  // Native touch in WebView2 can report screenX/Y relative to the moving window.
  const point = event.nativeEvent.getCoalescedEvents?.().at(-1) ?? event;
  return { x: window.screenX + point.clientX, y: window.screenY + point.clientY };
}

export function PillApp({ preferences }: { preferences: AppConfig["desktop"] | null }) {
  const { data: pill, error } = useSnapshot(fetchPillSnapshot, subscribePill);
  const { now, visible } = useVisibleClock();
  const [hovered, setHovered] = useState(false);
  const [interactionError, setInteractionError] = useState<string | null>(null);
  const pointer = useRef<Press | null>(null);
  const dragUpdates = useRef<PillDragUpdate[]>([]);
  const sendingDragUpdate = useRef(false);
  const desktop = isTauriRuntime();
  const mode = preferences?.pillMode === "quota-tps" ? "quota-tps" : "quota";
  const idleOpacity = Math.max(0, Math.min(1, preferences?.pillIdleOpacity ?? 0.72));

  const perform = (operation: Promise<void>) => {
    void operation.then(() => setInteractionError(null)).catch((err: unknown) => setInteractionError(String(err)));
  };

  const hover = (next: boolean, allowPreview = true) => {
    setHovered(next);
    if (desktop) perform(setPillHovered(next, allowPreview));
  };

  const queueDragUpdate = useCallback((update: PillDragUpdate) => {
    const updates = dragUpdates.current;
    if (update.phase === "move" && updates.at(-1)?.phase === "move") {
      updates[updates.length - 1] = update;
    } else {
      updates.push(update);
    }
    if (sendingDragUpdate.current) return;
    sendingDragUpdate.current = true;
    void (async () => {
      for (let next = updates.shift(); next; next = updates.shift()) {
        try {
          await updatePillDrag(next);
          setInteractionError(null);
        } catch (err) {
          setInteractionError(String(err));
        }
      }
      sendingDragUpdate.current = false;
    })();
  }, []);

  const releasePointer = useCallback((id?: number) => {
    const press = pointer.current;
    if (!press || (id !== undefined && press.id !== id)) return;
    pointer.current = null;
    if (press.target.hasPointerCapture(press.id)) press.target.releasePointerCapture(press.id);
    if (press.lastOffset) queueDragUpdate({ phase: "finish" });
  }, [queueDragUpdate]);

  useEffect(() => {
    const cancel = () => releasePointer();
    window.addEventListener("blur", cancel);
    return () => window.removeEventListener("blur", cancel);
  }, [releasePointer]);

  useEffect(() => {
    if (!visible) releasePointer();
  }, [releasePointer, visible]);

  const handlePointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (!desktop || !event.isPrimary) return;
    if (event.button !== 0) {
      if (event.pointerType === "mouse") hover(true, false);
      return;
    }
    releasePointer();
    event.currentTarget.setPointerCapture(event.pointerId);
    pointer.current = {
      id: event.pointerId,
      ...dragScreenPoint(event),
      scale: window.devicePixelRatio,
      target: event.currentTarget,
      lastOffset: null,
    };
  };

  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const origin = pointer.current;
    if (!origin || origin.id !== event.pointerId) return;
    if ((event.buttons & 1) === 0) {
      releasePointer(event.pointerId);
      return;
    }
    const point = dragScreenPoint(event);
    const dx = point.x - origin.x;
    const dy = point.y - origin.y;
    if (!origin.lastOffset && Math.max(Math.abs(dx), Math.abs(dy)) <= 4) return;
    if (event.pointerType === "mouse") {
      releasePointer(event.pointerId);
      hover(true, false);
      queueDragUpdate({ phase: "native" });
      return;
    }
    const offset = { dx: Math.round(dx * origin.scale), dy: Math.round(dy * origin.scale) };
    const previous = origin.lastOffset;
    if (previous) {
      // The WebView reports its origin in whole CSS pixels.
      const rounding = Math.ceil(origin.scale / 2);
      if (Math.abs(offset.dx - previous.dx) <= rounding) offset.dx = previous.dx;
      if (Math.abs(offset.dy - previous.dy) <= rounding) offset.dy = previous.dy;
      if (offset.dx === previous.dx && offset.dy === previous.dy) return;
    } else {
      setHovered(false);
    }
    origin.lastOffset = offset;
    queueDragUpdate({ phase: "move", ...offset });
  };

  const handlePointerUp = (event: PointerEvent<HTMLDivElement>) => {
    const press = pointer.current;
    if (event.button !== 0 || press?.id !== event.pointerId) return;
    releasePointer(event.pointerId);
    if (!press.lastOffset) {
      perform(togglePopover({ pointerType: event.pointerType }));
    }
  };

  const handleContextMenu = (event: MouseEvent<HTMLDivElement>) => {
    if (desktop) {
      event.preventDefault();
      releasePointer();
      perform(showPillMenu());
    }
  };

  const providers = pill?.providers.map((badge): PillProviderBadge => {
    const resetInSecs = secondsUntil(badge.resetAtMs, now);
    if (badge.freshness === "expired" || resetInSecs === 0) {
      return {
        ...badge,
        remainingPercent: null,
        resetInSecs: null,
        freshness: "expired",
        tone: "empty",
        isAlerting: false,
      };
    }
    return { ...badge, resetInSecs };
  }) ?? [];
  const failure = interactionError || error;

  return (
    <div
      onPointerEnter={(event) => {
        if (event.pointerType === "mouse") hover(true, event.buttons === 0);
      }}
      onPointerLeave={(event) => {
        if (event.pointerType === "mouse") hover(false);
      }}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={(event) => releasePointer(event.pointerId)}
      onLostPointerCapture={(event) => releasePointer(event.pointerId)}
      onContextMenu={handleContextMenu}
      onKeyDown={(event) => {
        if (desktop && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          perform(togglePopover({ keyboard: true }));
        }
      }}
      role={desktop ? "button" : undefined}
      aria-label={desktop ? "打开 AI Quota 快查" : undefined}
      aria-description={desktop && failure ? failure : undefined}
      tabIndex={desktop ? 0 : undefined}
      style={{ opacity: hovered ? 1 : idleOpacity }}
      className="pill-window glass-panel h-full w-full select-none overflow-hidden rounded-full text-xs text-quota-primary transition-opacity duration-200"
    >
      <div className="pill-strip" aria-label="悬停展开 AI Quota 胶囊">
        {providers.length === 0 ? (
          <span style={{ backgroundColor: tones.empty }} />
        ) : providers.map((badge) => (
          <span
            key={badge.provider}
            className={badge.isAlerting ? "animate-alert-dot" : ""}
            style={{ backgroundColor: tones[badge.tone] }}
          />
        ))}
      </div>
      <div className="pill-body">
        {interactionError || providers.length === 0 ? (
          <span className={failure ? "truncate text-quota-warn" : "truncate text-quota-secondary"}>
            {interactionError ? "操作失败" : error ? "读取失败" : pill ? "未启用平台" : "AI Quota"}
          </span>
        ) : providers.map((badge) => {
          const color = tones[badge.tone];
          const pct = badge.remainingPercent;
          const tps = badge.lastTps;
          const oldTps = tps !== null && isOldTps(badge.lastTpsAtMs, now);
          const estimate = badge.freshness === "offline-estimated";
          const stale = badge.freshness === "stale" || badge.freshness === "expired";
          const reset = badge.resetInSecs === null ? null : formatDurationShort(badge.resetInSecs);
          const detail = mode === "quota-tps"
            ? (oldTps ? "旧TPS" : tps === null ? reset : formatTokens(Math.round(tps)) + "t/s")
            : (badge.freshness === "live" && badge.tone === "danger" ? reset : null);
          return (
            <div key={badge.provider} className="flex min-w-0 flex-1 items-center justify-center gap-0.75">
              <ProviderLogo provider={badge.provider} size={20} alt={badge.shortLabel} />
              {pct !== null && (
                <span className="shrink-0 text-[11px] text-quota-secondary">{badge.windowLabel}</span>
              )}
              <span
                className={`num-tabular shrink-0 text-[13px] font-semibold${badge.isAlerting ? " pill-quota-alert" : ""}`}
                style={{ color: textTones[badge.tone] }}
              >
                {pct === null ? "—" : Math.round(pct) + "%"}
              </span>
              {stale || estimate ? (
                <span className="shrink-0 text-[11px] text-quota-secondary">
                  {stale ? "旧" : "估"}
                </span>
              ) : null}
              {detail ? (
                <span className="num-tabular truncate text-[11px] text-quota-secondary">{detail}</span>
              ) : mode === "quota" && pct !== null ? (
                <div className="h-1.5 w-full max-w-6 min-w-1.5 overflow-hidden rounded-full bg-quota-track">
                  <div className="h-full rounded-full transition-all" style={{ width: pct + "%", backgroundColor: color }} />
                </div>
              ) : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}

