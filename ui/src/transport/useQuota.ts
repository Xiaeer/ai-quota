import { useCallback, useEffect, useRef, useState } from "react";
import type { AppConfig } from "../types/quota";
import { getDesktopPreferences, isTauriRuntime, subscribeConfig, subscribeWindowVisibility } from "./client";

export function useSnapshot<T extends { revision: number; streamId?: string }>(
  fetchSnapshot: () => Promise<T>,
  subscribe: (update: (value: T) => void, ready?: () => void, error?: (message: string) => void) => () => void,
) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef<T | null>(null);
  const apply = useCallback((next: T) => {
    const current = latest.current;
    if (!current || next.streamId !== current.streamId || next.revision > current.revision) {
      latest.current = next;
      setData(next);
    }
    setError(null);
  }, []);

  const refresh = useCallback(async (read = fetchSnapshot, active: () => boolean = () => true) => {
    const requestedStream = latest.current?.streamId;
    try {
      const next = await read();
      const currentStream = latest.current?.streamId;
      if (active() && (currentStream === requestedStream || next.streamId === currentStream)) apply(next);
    } catch (err) {
      if (active() && latest.current?.streamId === requestedStream) {
        setError(`无法读取最新快照: ${String(err)}`);
      }
    }
  }, [apply, fetchSnapshot]);

  useEffect(() => {
    let active = true;
    const read = () => void refresh(fetchSnapshot, () => active);
    const cleanup = subscribe(
      (next) => { if (active) apply(next); },
      read,
      (message) => { if (active) setError(message); },
    );
    read();
    return () => {
      active = false;
      cleanup();
    };
  }, [apply, fetchSnapshot, refresh, subscribe]);

  return { data, error, apply, refresh, setError };
}

export function useDesktopPreferences(enabled: boolean): AppConfig["desktop"] | null {
  const [config, setConfig] = useState<AppConfig["desktop"] | null>(null);
  useEffect(() => {
    if (!enabled || !isTauriRuntime()) return;
    let active = true;
    let latest = 0;
    const read = () => {
      const request = ++latest;
      void getDesktopPreferences().then((value) => {
        if (active && request === latest) setConfig(value);
      }).catch((err: unknown) => {
        if (active && request === latest) console.error("无法读取桌面配置", err);
      });
    };
    const cleanup = subscribeConfig(read, read);
    read();
    return () => {
      active = false;
      cleanup();
    };
  }, [enabled]);
  return config;
}

export function useVisibleClock() {
  const [visible, setVisible] = useState(() => !isTauriRuntime() && !document.hidden);
  const [now, setNow] = useState(Date.now);
  useEffect(() => subscribeWindowVisibility(setVisible), []);
  useEffect(() => {
    if (!visible) return;
    const tick = () => setNow(Date.now());
    tick();
    const timer = window.setInterval(tick, 1_000);
    return () => window.clearInterval(timer);
  }, [visible]);
  return { now, visible };
}

