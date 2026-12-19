import { memo, useContext, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, type DownloadHistoryRange, type DownloadHistoryMetric, type DownloadHistoryData } from "../lib/api";
import { formatBytes } from "../lib/media";
import { formatRate } from "../lib/status";
import "./DownloadHistory.css";
import { MotionPaused } from "../lib/uiMotion";

const ranges: Record<DownloadHistoryRange, string> = {
  minute: "1 minute", quarterHour: "15 minutes", session: "Session",
  week: "7 days", month: "30 days", year: "365 days",
};
const DAY = 86_400;
const metrics: Record<DownloadHistoryMetric, string> = {
  speed: "Download speed", data: "Data downloaded", files: "Files completed",
};

function stamp(at: number, range: DownloadHistoryRange, utc = false) {
  const options: Intl.DateTimeFormatOptions = range === "minute" || range === "quarterHour"
    ? { hour: "numeric", minute: "2-digit", second: "2-digit" }
    : { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" };
  if (utc) {
    options.timeZone = "UTC";
    if (range !== "week") {
      delete options.hour;
      delete options.minute;
    }
  }
  return new Date(at * 1000).toLocaleString(undefined, options);
}

const Chart = memo(function Chart({ data, metric, range, bits }: {
  data?: DownloadHistoryData;
  metric: DownloadHistoryMetric;
  range: DownloadHistoryRange;
  bits: boolean;
  paused: boolean;
}) {
  if (!data?.points.length) return <p className="muted small download-history-empty">No download history recorded for this period.</p>;
  const peak = Math.max(...data.points.map(([, value]) => value));
  const top = Math.max(1, peak);
  const format = (n: number) => metric === "speed" ? formatRate(n, bits) : metric === "data" ? formatBytes(n) : n.toLocaleString();
  const w = 800;
  const h = 88;
  const span = Math.max(data.bucketSeconds, data.to - data.from);
  const x = (at: number) => Math.max(0, Math.min(w, (at - data.from) * w / span));
  const y = (val: number) => h - 2 - (h - 12) * val / top;
  const bucketWidth = data.bucketSeconds * w / span;
  const line = data.points.map(([at, value], i) => {
    // Break the trace when the app wasn't taking samples.
    const continued = i > 0 && at - data.points[i - 1][0] <= data.bucketSeconds;
    const point = `${x(at)},${y(value)}`;
    return continued ? `L${point}` : `M${point}h0.5 M${point}`;
  }).join(" ");
  const historic = range === "week" || range === "month" || range === "year";
  const unit = metric === "speed"
    ? (range === "session" ? "Average speed per time bucket" : "Samples every second")
    : historic ? (data.bucketSeconds === DAY ? "Totals by UTC day" : "Totals by UTC hour")
      : `Totals per ${data.bucketSeconds / 60} min`;
  return (
    <>
      <div className="download-history-caption muted small">
        <span>{unit}</span>
        <span>{metric === "speed" ? `${range === "session" ? "Peak average" : "Peak"} ${format(peak)}` : `Total ${format(data.total)}`}</span>
      </div>
      <svg className="download-history-chart" viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none"
        role="img" aria-label={`${metrics[metric]}, ${ranges[range]}`}>
        {[0.25, 0.5, 0.75, 1].map((p) => <line key={p} x1="0" x2={w} y1={h * p - 1} y2={h * p - 1} className="download-history-grid" />)}
        {metric === "speed" ? <path d={line} className="download-history-line" /> : data.points.map(([at, value, seconds]) => (
          <rect key={at} className="download-history-bar" x={x(at)} y={y(value)}
            width={Math.max(1, Math.min(w - x(at), bucketWidth * 0.85))} height={h - y(value)}>
            <title>{stamp(at, range, historic)}: {format(value)}{historic && seconds > 0 ? ` · ${(seconds / 60).toFixed(1)} min recorded` : ""}</title>
          </rect>
        ))}
      </svg>
      <div className="download-history-caption muted small">
        <span>{stamp(data.from, range, historic)}</span>
        <span>{stamp(data.to, range, historic)}</span>
      </div>
    </>
  );
}, (prior, next) => (next.paused && prior.data != null) ||
  (prior.data === next.data && prior.metric === next.metric && prior.range === next.range && prior.bits === next.bits));

export function DownloadHistory({ bits }: { bits: boolean }) {
  const paused = useContext(MotionPaused);
  const [metric, setMetric] = useState<DownloadHistoryMetric>("speed");
  const [range, setRange] = useState<DownloadHistoryRange>("minute");
  const [earlierEnds, setEarlierEnds] = useState<number[]>([]);
  const end = earlierEnds.at(-1) ?? null;
  const wideRange = range === "week" || range === "month" || range === "year" ? range : null;
  const available: DownloadHistoryRange[] = metric === "speed"
    ? ["minute", "quarterHour", "session"]
    : ["session", "week", "month", "year"];
  const result = useQuery({
    queryKey: ["downloadHistory", metric, range, end],
    queryFn: () => api.downloadHistory(metric, range, end),
    // Paint an initial snapshot even when automatic refresh is paused.
    staleTime: paused ? Infinity : 0,
    refetchInterval: paused || end != null ? false : metric === "speed" ? 1000 : 20_000,
    retry: false,
  });
  return (
    <div className="download-history">
      <div className="download-history-controls">
        <select aria-label="Download history metric" value={metric} onChange={(e) => {
          const next = e.target.value as DownloadHistoryMetric;
          setMetric(next);
          if (next === "speed" && wideRange) setRange("minute");
          if (next !== "speed" && (range === "minute" || range === "quarterHour")) setRange("session");
          setEarlierEnds([]);
        }}>
          {Object.entries(metrics).map(([k, label]) => <option key={k} value={k}>{label}</option>)}
        </select>
        <select aria-label="Download history range" value={range} onChange={(e) => {
          setRange(e.target.value as DownloadHistoryRange);
          setEarlierEnds([]);
        }}>
          {available.map((k) => <option key={k} value={k}>{ranges[k]}</option>)}
        </select>
        {wideRange && <>
          <button type="button" className="btn" aria-label="Earlier period"
            disabled={!result.data || result.data.from < Date.now() / 1000 - DAY * 731}
            onClick={() => setEarlierEnds((prev) => [...prev, result.data!.from])}>‹ Earlier</button>
          <button type="button" className="btn" aria-label="Later period" disabled={end == null} onClick={() => setEarlierEnds((prev) => prev.slice(0, -1))}>Later ›</button>
        </>}
      </div>
      {result.isError && !result.data ? <p className="muted small">Could not read download history.</p>
        : result.isPending ? <p className="muted small download-history-empty">Loading download history…</p>
        : <Chart data={result.data} {...{ metric, range, bits, paused }} />}
    </div>
  );
}
