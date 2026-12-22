import { Fragment, useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { useMatch, useNavigate } from "react-router-dom";
import { api, type ActivityJob } from "../lib/api";
import { formatBytes } from "../lib/media";
import { formatRate, setWantSystem, useStatusSnapshot } from "../lib/status";
import { SpeedGraph } from "./SpeedGraph";
import { ArchiveJobProgress } from "./ArchiveJobProgress";

const COMPACT_JOBS = 3;

export function StatusJobs({ jobs, compact = false }: { jobs: ActivityJob[]; compact?: boolean }) {
  return jobs.map((j) => {
    const count = (compact || !j.archive) && j.total > 0 ? `${j.done.toLocaleString()}/${j.total.toLocaleString()}` : "";
    const exporting = j.kind === "booru-export";
    const sharingCache = j.kind === "booru-contribution";
    const hydrus = j.kind === "hydrus";
    const verifyingLibrary = j.kind === "library-verify";
    const countLabel = count && (exporting ? `${count} posts` : sharingCache ? `${count} archives` : hydrus ? `${count} files processed` : count);
    const full = [j.label, j.detail, countLabel].filter(Boolean).join(" · ");
    const line = (
      <div className={`status-line${compact ? "" : " status-job-full"}`} title={compact ? full : undefined}>
        <span className="status-dot-mini job" />
        <span className={compact ? "ellipsis" : ""}>
          {j.label}
          {!compact && j.detail && <span className="muted"> · {j.detail}</span>}
        </span>
        {count && <span className="muted status-count">{compact ? `${Math.floor((j.done / j.total) * 100)}%` : countLabel}</span>}
      </div>
    );
    if (j.archive && !compact) return (
      <div key={j.id} className="status-export-progress">
        {line}
        <ArchiveJobProgress job={j} showPhase={false} />
      </div>
    );
    return (exporting || sharingCache || hydrus || verifyingLibrary) && !compact ? (
      <div key={j.id} className="status-export-progress">
        {line}
        <progress aria-label={exporting ? "Booru cache export progress" : hydrus ? "Hydrus send progress" : j.label}
          aria-valuetext={countLabel || undefined}
          max={j.total || 1} value={j.total > 0 ? Math.min(j.done, j.total) : undefined} />
      </div>
    ) : <Fragment key={j.id}>{line}</Fragment>;
  });
}

function beside(el: HTMLElement) {
  const r = el.getBoundingClientRect();
  const bottom = Math.max(8, window.innerHeight - r.bottom);
  return {
    left: Math.max(8, Math.min(r.right - 2, window.innerWidth - 300)),
    bottom,
    maxHeight: Math.min(480, window.innerHeight * 0.7, window.innerHeight - bottom - 8),
  };
}

/** A compact view in the sidebar and a wider, scrollable view beside it. */
export function StatusPanel() {
  const nav = useNavigate();
  const home = !!useMatch("/");
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const on = settings.data?.statusPanel ?? false;
  const bits = settings.data?.statusBits ?? false;
  const [panel, setPanel] = useState<ReturnType<typeof beside> | null>(null);
  const system = (home || (on && !!panel)) && (settings.data?.statusSystem ?? false);
  useEffect(() => {
    setWantSystem(system);
    return () => setWantSystem(false);
  }, [system]);
  // Home listens to this same snapshot instead of starting another poll.
  const snap = useStatusSnapshot(on || home).data;
  const summary = useQuery({ queryKey: ["dlSummary"], queryFn: api.downloadSummary, enabled: false }).data;
  if (!on || !snap) return null;

  const { jobs, db, net, usage } = snap;
  const dbBusy = db.held.length > 0 || db.waiting > 0;
  const paused = settings.data?.paused;
  const dl = summary && summary.active + summary.queued + summary.paused > 0;
  const failures = summary?.failed ?? 0;

  return (
    <div
      className="status-panel"
      onMouseEnter={(e) => setPanel(beside(e.currentTarget))}
      onMouseLeave={(e) => {
        if (!e.currentTarget.contains(document.activeElement) || !document.activeElement?.matches(":focus-visible")) setPanel(null);
      }}
      onFocus={(e) => {
        if (e.target.matches(":focus-visible")) setPanel(beside(e.currentTarget));
      }}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget) && !e.currentTarget.matches(":hover")) setPanel(null);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !panel) return;
        e.stopPropagation();
        setPanel(null);
      }}
    >
      <button
        type="button"
        className="status-line status-top"
        aria-label="Activity details"
        aria-expanded={!!panel}
        aria-controls="activity-details"
        onClick={(e) => {
          const anchor = e.currentTarget.parentElement;
          if (anchor) setPanel(panel ? null : beside(anchor));
        }}
      >
        <SpeedGraph history={net.history} faint className="status-graph" />
        <span className="status-rate">↓ {formatRate(net.rate, bits)}</span>
        {jobs.length > 0 && <span className="muted">· {jobs.length} job{jobs.length === 1 ? "" : "s"}</span>}
        <span className="status-expand" aria-hidden="true">›</span>
      </button>
      {(dl || paused || failures > 0) && summary && (
        <button className="status-line" onClick={() => (setPanel(null), nav("/downloads"))} title="Downloads">
          <span className="status-dot-mini dl" />
          <span className="ellipsis">
            {paused ? "Downloads paused" : `${summary.active} active · ${summary.queued.toLocaleString()} queued`}
            {failures > 0 && <span className="err-text"> · {failures} failed</span>}
          </span>
        </button>
      )}
      <StatusJobs jobs={jobs.slice(0, COMPACT_JOBS)} compact />
      {jobs.length > COMPACT_JOBS && <div className="status-line muted">+{jobs.length - COMPACT_JOBS} more</div>}
      {dbBusy && (
        <div className="status-line warn-text">
          <span className="status-dot-mini db" />
          <span className="ellipsis">Database busy{db.waiting > 0 && ` · ${db.waiting} waiting`}</span>
        </div>
      )}
      {panel && (
        <section id="activity-details" className="status-pop" style={panel} aria-label="Activity details" tabIndex={0}>
          <h2>Activity</h2>
          <StatusJobs jobs={jobs} />
          {jobs.length === 0 && <p className="muted small">No background jobs running.</p>}
          {summary && (
            <div className="status-line">
              {summary.active} downloading · {summary.queued.toLocaleString()} queued · {summary.paused} paused · {failures} failed
            </div>
          )}
          <div className="status-line muted" title="Network traffic includes downloads, media, thumbnails and site pages">
            {formatBytes(net.total)} this session · peak {formatRate(net.peak, bits)}
          </div>
          {system && usage && (
            <div className="status-line muted">
              CPU {usage.cpu.toFixed(usage.cpu < 10 ? 1 : 0)}% · RAM {formatBytes(usage.memory)}
            </div>
          )}
          <div className="status-line muted">
            Database: {db.inUse} in use{db.waiting > 0 && ` · ${db.waiting} waiting`}
          </div>
          {db.held.map((h, i) => (
            <div key={i} className="status-line warn-text" title={h.at}>{h.area}: held {h.secs.toFixed(1)} s</div>
          ))}
        </section>
      )}
    </div>
  );
}
