import { NetworkPause } from "../components/NetworkPause";
import { LoginStatusRing, type LoginStatuses } from "../components/LoginStatus";
import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { getVersion } from "@tauri-apps/api/app";
import { Link } from "react-router-dom";
import stashLogo from "../../docs/images/stashddl-logo.svg";
import stashLogoPng from "../../docs/images/stashddl-logo.png";
import stashWordmark from "../assets/stashddl-wordmark.svg";
import { AboutDialog } from "../components/AboutDialog";
import { BuildActivity, useBuildActivity } from "../components/BuildTracker";
import { SpeedGraph } from "../components/SpeedGraph";
import { StatusJobs } from "../components/StatusPanel";
import { api, type ActivityJob, type Progress } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes } from "../lib/media";
import { formatRate, useStatusSnapshot } from "../lib/status";
import { useCurrentSite } from "../lib/site";

const ACTIVE_KEY = ["downloads", "home-active"];
const ACTIVE_LIMIT = 4;

function Metric({ label, value }: { label: string; value?: string | number | null }) {
  return <div><dt>{label}</dt><dd>{typeof value === "number" ? value.toLocaleString() : value ?? "—"}</dd></div>;
}

function HomeActivity({ jobs, active, bits, trackBuilds }: { jobs?: ActivityJob[]; active: number; bits: boolean; trackBuilds: boolean }) {
  const builds = useBuildActivity(trackBuilds);
  const qc = useQueryClient();
  const running = useQuery({
    queryKey: ACTIVE_KEY,
    queryFn: () => api.downloads("active", ACTIVE_LIMIT),
    enabled: active > 0,
    staleTime: 0,
  });
  const rows = active > 0 ? running.data : undefined;
  const [progress, setProgress] = useState<Record<number, Progress>>({});
  const refreshTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const refresh = () => {
    if (active === 0 || refreshTimer.current) return;
    refreshTimer.current = setTimeout(() => {
      refreshTimer.current = null;
      void qc.invalidateQueries({ queryKey: ACTIVE_KEY });
    }, 750);
  };
  useEffect(() => () => {
    if (refreshTimer.current) clearTimeout(refreshTimer.current);
  }, []);
  useTauriEvent<number>("download-status", (id) => {
    setProgress((old) => {
      if (!(id in old)) return old;
      const next = { ...old };
      delete next[id];
      return next;
    });
    refresh();
  });
  useTauriEvent("downloads-changed", refresh);
  useTauriEvent<Progress>("download-progress", (p) => {
    if (rows?.some((r) => r.id === p.id)) setProgress((old) => ({ ...old, [p.id]: p }));
  });
  useEffect(() => {
    setProgress((old) => {
      const keep = Object.values(old).filter((p) => rows?.some((r) => r.id === p.id));
      return keep.length === Object.keys(old).length ? old : Object.fromEntries(keep.map((p) => [p.id, p]));
    });
  }, [rows]);
  const more = rows?.length === ACTIVE_LIMIT ? Math.max(0, active - ACTIVE_LIMIT) : 0;
  return (
    <section className="card home-activity" aria-labelledby="home-activity-title">
      <div className="row between gap">
        <h2 id="home-activity-title">Activity</h2>
        {active > 0 && <Link className="link small" to="/downloads">View downloads{more > 0 ? ` (+${more.toLocaleString()} more)` : ""}</Link>}
      </div>
      {rows?.length ? (
        <ul className="home-active-list">
          {rows.map((r) => {
            const p = progress[r.id];
            const done = p?.doneBytes ?? r.doneBytes;
            const total = p?.totalBytes ?? r.totalBytes;
            const bytes = total ? `${formatBytes(done)} / ${formatBytes(total)}` : formatBytes(done);
            return (
              <li className="home-active-download" key={r.id}>
                <span className="ellipsis" title={r.name}>{r.name}</span>
                <progress
                  aria-label={`Downloading ${r.name}`}
                  max={total || undefined}
                  value={total ? Math.min(done, total) : undefined}
                />
                <span className="muted small">{bytes}{!!p?.speed && ` · ${formatRate(p.speed, bits)}`}</span>
              </li>
            );
          })}
        </ul>
      ) : active > 0 && (
        <div className="muted small">
          {running.isError ? "Couldn’t read active downloads." : running.isPending ? "Loading active downloads…" : "No active downloads to show."}
        </div>
      )}
      {!!jobs?.length && <StatusJobs jobs={jobs} />}
      <BuildActivity {...builds} />
      {active === 0 && !jobs?.length && !builds.building.length && <div className="muted small">{jobs ? "No downloads or background jobs running." : "Activity unavailable."}</div>}
    </section>
  );
}

export function HomePage({ signIns }: { signIns: LoginStatuses }) {
  const about = useRef<HTMLDialogElement>(null);
  const logo = useRef<HTMLDialogElement>(null);
  const { site } = useCurrentSite();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings }).data;
  const status = useStatusSnapshot(false).data;
  const downloads = useQuery({ queryKey: ["dlSummary"], queryFn: api.downloadSummary, enabled: false }).data;
  const disk = useQuery({ queryKey: ["diskUsage"], queryFn: () => api.diskUsage(), refetchInterval: 60_000 }).data;
  const storage = useQuery({ queryKey: ["storageInfo"], queryFn: api.storageInfo }).data;
  const version = useQuery({ queryKey: ["appVersion"], queryFn: getVersion, staleTime: Infinity }).data;
  const channel = useQuery({ queryKey: ["buildChannel"], queryFn: api.buildChannel, staleTime: Infinity }).data;
  const bits = settings?.statusBits ?? false;
  const usage = settings?.statusSystem ? status?.usage : null;

  return (
    <div className="page home-page">
      <header className="home-intro">
        <button type="button" className="home-logo-button" aria-label="View full-size StashDDL logo" aria-haspopup="dialog" onClick={() => logo.current?.showModal()}>
          <img src={stashLogo} alt="" width="330" height="220" />
        </button>
        <div>
          <h1>Welcome to <img className="home-wordmark" src={stashWordmark} alt="StashDDL" width="1232" height="190" /></h1>
          <p className="muted">Browse, pick up your downloads, or watch what the app is doing.</p>
          <div className="row gap wrap">
            <Link className="btn primary" to={`/browse/${site}`}>Browse creators</Link>
            <Link className="btn" to="/library">Downloaded</Link>
            <Link className="btn" to="/downloads">Downloads</Link>
            <Link className="btn ghost" to="/settings#accounts">Account settings</Link>
            <button className="btn ghost" type="button" aria-haspopup="dialog" onClick={() => about.current?.showModal()}>About</button>
          </div>
        </div>
      </header>
      <dialog ref={logo} className="home-logo-dialog" aria-label="StashDDL logo" onClick={(e) => {
        if (e.target === e.currentTarget) e.currentTarget.close();
      }}>
        <button type="button" className="icon-btn" aria-label="Close logo viewer" onClick={() => logo.current?.close()}>×</button>
        <img src={stashLogoPng} width="1535" height="1024" loading="lazy" alt="StashDDL mascot and wordmark" />
      </dialog>
      <AboutDialog dialogRef={about} version={version} channel={channel} />
      <section className="card home-overview" aria-labelledby="home-overview-title">
        <div className="row between gap">
          <h2 id="home-overview-title">Overview</h2>
          <div className="row gap wrap"><LoginStatusRing status={signIns} /><NetworkPause /></div>
        </div>
        <div className="home-overview-grid">
          <div>
            <h3>Network this session</h3>
            <dl className="home-metrics">
              <Metric label="Current" value={status && formatRate(status.net.rate, bits)} />
              <Metric label="Peak" value={status && formatRate(status.net.peak, bits)} />
              <Metric label="Data received" value={status && formatBytes(status.net.total)} />
            </dl>
          </div>
          <div>
            <h3>Library storage</h3>
            <dl className="home-metrics">
              <Metric label="Files in download folder" value={disk?.libraryFiles} />
              <Metric label="Library size" value={disk && formatBytes(disk.libraryBytes)} />
              <Metric label="Free on drive" value={disk?.free == null ? null : formatBytes(disk.free)} />
            </dl>
          </div>
          <div>
            <h3>Downloads{settings?.paused && <span className="muted small"> · Paused</span>}</h3>
            <dl className="home-metrics">
              <Metric label="Active" value={downloads?.active} />
              <Metric label="Queued" value={downloads?.queued} />
              <Metric label="Paused" value={downloads?.paused} />
              <Metric label="Failed" value={downloads?.failed} />
              <Metric label="Completed" value={downloads?.done} />
            </dl>
          </div>
          <div>
            <h3>Client</h3>
            <dl className="home-metrics">
              <Metric label="Version" value={version && `v${version}${channel ? ` · ${channel}` : ""}`} />
              <Metric label="Data mode" value={storage && (storage.portable ? "Portable" : "Installed")} />
              {settings?.statusSystem && <>
                <Metric label="CPU" value={usage && `${usage.cpu.toFixed(1)}%`} />
                <Metric label="RAM" value={usage && formatBytes(usage.memory)} />
              </>}
              <Metric label="Database connections" value={status?.db.inUse} />
              {!!status?.db.waiting && <Metric label="Database connections waiting" value={status.db.waiting} />}
            </dl>
          </div>
        </div>
        {status && <SpeedGraph history={status.net.history} className="home-graph" />}
      </section>
      <HomeActivity jobs={status?.jobs} active={downloads?.active ?? 0} bits={bits} trackBuilds={settings?.autoCheckUpdates ?? false} />
    </div>
  );
}
