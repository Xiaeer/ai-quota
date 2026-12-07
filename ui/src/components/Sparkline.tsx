import type { ThrottleStatus, TpsSamplePoint } from "../types/quota";

interface SparklineProps {
  samples: readonly TpsSamplePoint[];
  baselineTps: number | null;
  status: ThrottleStatus;
  width?: number;
  height?: number;
}

export function Sparkline({
  samples,
  baselineTps,
  status,
  width = 86,
  height = 22,
}: SparklineProps) {
  if (samples.length === 0) {
    return (
      <div
        className="flex items-center justify-center text-xs text-quota-muted"
        style={{ width, height }}
      >
        —
      </div>
    );
  }

  const values = samples.map((s) => s.tps);
  const allVals = baselineTps !== null ? [...values, baselineTps] : values;
  const minVal = Math.min(...allVals) * 0.85;
  const maxVal = Math.max(...allVals) * 1.1;
  const span = Math.max(maxVal - minVal, 1);

  const padX = 3;
  const padY = 3;
  const innerW = width - padX * 2;
  const innerH = height - padY * 2;

  const coords = samples.map((s, idx) => {
    const x =
      samples.length === 1
        ? width / 2
        : padX + (idx / (samples.length - 1)) * innerW;
    const y = padY + innerH - ((s.tps - minVal) / span) * innerH;
    return { x, y, sample: s };
  });

  const linePath = coords
    .map((c, idx) => `${idx === 0 ? "M" : "L"}${c.x.toFixed(1)},${c.y.toFixed(1)}`)
    .join(" ");

  const areaPath =
    coords.length > 1
      ? `${linePath} L${coords[coords.length - 1].x.toFixed(1)},${(height - padY).toFixed(1)} L${coords[0].x.toFixed(1)},${(height - padY).toFixed(1)} Z`
      : "";

  const strokeColor =
    status === "throttled"
      ? "var(--spark-danger)"
      : status === "slow"
        ? "var(--spark-warn)"
        : "var(--spark-good)";

  const baselineY =
    baselineTps !== null
      ? padY + innerH - ((baselineTps - minVal) / span) * innerH
      : null;

  const last = coords[coords.length - 1];
  const titleText = samples
    .map((s) => `${s.tps.toFixed(1)} t/s`)
    .join(" → ");

  return (
    <svg
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className="overflow-visible shrink-0"
      aria-label="TPS 趋势"
    >
      <title>{`最近 ${samples.length} 次输出 TPS: ${titleText}${baselineTps ? ` (7日基线 ${baselineTps.toFixed(1)} t/s)` : ""}`}</title>
      {baselineY !== null && (
        <line
          x1={padX}
          y1={baselineY}
          x2={width - padX}
          y2={baselineY}
          stroke="var(--border-strong)"
          strokeWidth="1"
          strokeDasharray="2 2"
        />
      )}
      {areaPath && (
        <path d={areaPath} fill={strokeColor} fillOpacity="0.14" />
      )}
      {coords.length > 1 && (
        <path
          d={linePath}
          fill="none"
          stroke={strokeColor}
          strokeWidth="1.6"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      )}
      <circle cx={last.x} cy={last.y} r="2.5" fill={strokeColor} />
    </svg>
  );
}
