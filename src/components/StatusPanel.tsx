import { useEffect } from "react";
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "react-router-dom";
import { api, type ActivityJob } from "../lib/api";
import { formatBytes } from "../lib/media";
import { formatRate, setWantSystem, useStatusSnapshot } from "../lib/status";
import { usePersistent } from "../lib/usePersistent";
import { SpeedGraph } from "./SpeedGraph";

/** Jobs shown while folded; the rest come with "+N more". */
const FOLDED_JOBS = 3;

function jobText(j: ActivityJob): string {
  const count = j.total > 0 ? ` ${j.done.toLocaleString()}/${j.total.toLocaleString()}` : "";
  return `${j.label}${j.detail ? ` · ${j.detail}` : ""}${count}`;
}

/**
 * The sidebar's status panel: network speed (with a small live graph
 * behind it) and the downloads, the background jobs running now, and the
 * database when something holds it. Click the top line to unfold: every
 * job, this session's traffic and (if on) the app's CPU and memory.
 */
export function StatusPanel() {
  const nav = useNavigate();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const on = settings.data?.statusPanel ?? false;
  const bits = settings.data?.statusBits ?? false;
  const [open, setOpen] = usePersistent("status-panel-open", false);
  const system = open && (settings.data?.statusSystem ?? false);
  useEffect(() => setWantSystem(system), [system]);
  const snap = useStatusSnapshot(on).data;
  const summary = useQuery({ queryKey: ["dlSummary"], queryFn: api.downloadSummary, refetchInterval: 5000, enabled: on }).data;
  if (!on || !snap) return null;

  const jobs = snap.jobs;
  const shownJobs = open ? jobs : jobs.slice(0, FOLDED_JOBS);
  const held = snap.db.held;
  const dbBusy = held.length > 0 || snap.db.waiting > 0;
  const paused = settings.data?.paused;
  const dl = summary && summary.active + summary.queued > 0;

  return (
    <div className="status-panel">
      <button className="status-line status-top" onClick={() => setOpen(!open)} title={open ? "Fold" : "Unfold: all jobs, traffic, CPU and memory"}>
        <SpeedGraph history={snap.net.history} faint className="status-graph" />
        <span className={`fold-arrow${open ? "" : " folded"}`}>▾</span>
        <span className="status-rate">↓ {formatRate(snap.net.rate, bits)}</span>
        {jobs.length > 0 && <span className="muted">· {jobs.length} job{jobs.length === 1 ? "" : "s"}</span>}
      </button>
      {(dl || paused) && summary && (
        <button className="status-line" onClick={() => nav("/downloads")} title="Downloads">
          <span className="status-dot-mini dl" />
          <span className="ellipsis">
            {paused ? "Downloads paused · " : ""}
            {summary.active} downloading · {summary.queued.toLocaleString()} queued
            {summary.failed > 0 && <span className="err-text"> · {summary.failed} failed</span>}
          </span>
        </button>
      )}
      {shownJobs.map((j) => (
        <div key={j.id} className="status-line" title={jobText(j)}>
          <span className="status-dot-mini job" />
          <span className="ellipsis">
            {j.label}
            {j.detail && <span className="muted"> · {j.detail}</span>}
          </span>
          {j.total > 0 && <span className="muted status-count">{Math.floor((j.done / j.total) * 100)}%</span>}
        </div>
      ))}
      {!open && jobs.length > FOLDED_JOBS && (
        <button className="status-line muted" onClick={() => setOpen(true)}>
          +{jobs.length - FOLDED_JOBS} more
        </button>
      )}
      {dbBusy && (
        <div
          className="status-line warn-text"
          title={[
            ...held.map((h) => `${h.area}: held ${h.secs.toFixed(1)} s (${h.at})`),
            snap.db.waiting ? `${snap.db.waiting} waiting for a database connection` : "",
          ]
            .filter(Boolean)
            .join("\n")}
        >
          <span className="status-dot-mini db" />
          <span className="ellipsis">
            {held.length ? `Database held ${held[0].secs.toFixed(0)} s · ${held[0].area}` : "Database busy"}
            {snap.db.waiting > 0 && ` · ${snap.db.waiting} waiting`}
          </span>
        </div>
      )}
      {open && (
        <div className="status-line muted" title="Read from the network this session (downloads, media, thumbnails, site pages)">
          <span className="ellipsis">
            {formatBytes(snap.net.total)} this session · peak {formatRate(snap.net.peak, bits)}
          </span>
        </div>
      )}
      {open && snap.usage && (
        <div className="status-line muted" title="The app with its web view (all cores together)">
          <span className="ellipsis">
            CPU {snap.usage.cpu.toFixed(snap.usage.cpu < 10 ? 1 : 0)}% · RAM {formatBytes(snap.usage.memory)}
          </span>
        </div>
      )}
      {open && (
        <div className="status-line muted">
          <span className="ellipsis">Database: {snap.db.inUse} connection{snap.db.inUse === 1 ? "" : "s"} in use</span>
        </div>
      )}
    </div>
  );
}
