import { useEffect, useState } from "react";
import { fetchSessionRequests } from "../transport/client";
import type { ProviderId, SessionRequestsPage } from "../types/quota";
import { formatTokens } from "../utils/format";

type PageResult =
  | { before: string | null; page: SessionRequestsPage; error?: never }
  | { before: string | null; error: string; page?: never };

function formatElapsed(ms: number | null): string {
  if (ms === null) return "—";
  if (ms < 1) return "<1 ms";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(2)} s`;
}

export function SessionRequestDetails({
  provider,
  sessionId,
  revision,
}: {
  provider: ProviderId;
  sessionId: string;
  revision: number;
}) {
  const [history, setHistory] = useState<(string | null)[]>([null]);
  const [result, setResult] = useState<PageResult | null>(null);
  const [retry, setRetry] = useState(0);
  const before = history.at(-1) ?? null;
  const current = result?.before === before ? result : null;
  const page = current?.page;
  const next = page?.nextCursor ?? null;

  useEffect(() => {
    const controller = new AbortController();
    void fetchSessionRequests(provider, sessionId, before, controller.signal).then(
      (page) => {
        if (!controller.signal.aborted) setResult({ before, page });
      },
      (error: unknown) => {
        if (!controller.signal.aborted) setResult({ before, error: String(error) });
      },
    );
    return () => controller.abort();
  }, [provider, sessionId, before, revision, retry]);

  const buttonClass = "rounded-md border border-quota-border px-2.5 py-1 text-xs text-quota-primary hover:bg-quota-surface disabled:opacity-45";

  return (
    <div className="space-y-2.5 rounded-lg bg-quota-surface p-3 [contain:inline-size]">
      {current?.error !== undefined ? (
        <div className="flex flex-wrap items-center gap-2 text-quota-warn" role="status">
          <span title={current.error}>无法读取请求明细</span>
          <button type="button" className={buttonClass} onClick={() => {
            setResult(null);
            setRetry((value) => value + 1);
          }}>重试</button>
        </div>
      ) : !page ? (
        <p className="text-quota-secondary" role="status">正在读取请求明细…</p>
      ) : page.items.length === 0 ? (
        <p className="text-quota-secondary" role="status">本页暂无请求记录</p>
      ) : (
        <>
          <p className="text-xs text-quota-secondary">
            {provider === "codex"
              ? "耗时和 TPS 根据日志推算。TPS 按非推理输出 Token 除以输出耗时计算。"
              : "耗时和 TPS 根据相邻日志步骤的时间差推算。"}
          </p>
          <div key={before} className="max-h-[24rem] overflow-auto rounded-md border border-quota-border">
            <table aria-label="请求明细" className="w-full whitespace-nowrap text-left text-xs">
              <thead className="sticky top-0 z-10 bg-quota-sidebar text-quota-secondary">
                <tr>
                  <th scope="col" className="px-2.5 py-2">记录时间</th>
                  <th scope="col" className="px-2.5 py-2">模型</th>
                  <th scope="col" className="px-2.5 py-2 text-right">总输入</th>
                  <th scope="col" className="px-2.5 py-2 text-right">缓存命中率</th>
                  <th scope="col" className="px-2.5 py-2 text-right">输出</th>
                  <th scope="col" className="px-2.5 py-2 text-right">耗时</th>
                  <th scope="col" className="px-2.5 py-2 text-right">输出 TPS</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-quota-border num-tabular">
                {page.items.map((item) => (
                  <tr key={item.id}>
                    <td className="px-2.5 py-2">{new Date(item.timestampMs).toLocaleString("zh-CN", { hour12: false })}</td>
                    <td className="px-2.5 py-2">
                      {item.model}
                      {provider === "codex" && <div className="capitalize text-quota-secondary">{item.serviceTier}</div>}
                    </td>
                    <td className="px-2.5 py-2 text-right">
                      {formatTokens(item.totalInputTokens, false)}
                      <div className="text-quota-secondary">未缓存 {formatTokens(item.uncachedInputTokens, false)}</div>
                    </td>
                    <td className="px-2.5 py-2 text-right">
                      <span className="text-quota-good">{item.cacheHitRatePct.toFixed(1)}%</span>
                      <div className="text-quota-secondary">读取 {formatTokens(item.cacheReadTokens, false)}</div>
                      {item.cacheWriteTokens > 0 && <div className="text-quota-secondary">写入 {formatTokens(item.cacheWriteTokens, false)}</div>}
                    </td>
                    <td className="px-2.5 py-2 text-right">
                      {formatTokens(item.outputTokens, false)}
                      {item.reasoningTokens > 0 && <div className="text-quota-secondary">推理 {formatTokens(item.reasoningTokens, false)}</div>}
                    </td>
                    <td className="px-2.5 py-2 text-right">
                      {formatElapsed(item.durationMs)}
                      {item.outputDurationMs !== null && item.outputDurationMs !== item.durationMs && (
                        <div className="text-quota-secondary">输出 {formatElapsed(item.outputDurationMs)}</div>
                      )}
                    </td>
                    <td className="px-2.5 py-2 text-right">{item.tps === null ? "—" : `${item.tps.toFixed(1)} t/s`}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </>
      )}
      {(history.length > 1 || next !== null) && (
        <div className="flex items-center justify-end gap-2">
          <button type="button" className={buttonClass} disabled={history.length === 1}
            onClick={() => setHistory((cursors) => cursors.slice(0, -1))}>上一页</button>
          <span className="text-xs text-quota-secondary" aria-live="polite">第 {history.length} 页</span>
          <button type="button" className={buttonClass} disabled={next === null}
            onClick={() => next !== null && setHistory((cursors) => [...cursors, next])}>下一页</button>
        </div>
      )}
    </div>
  );
}
