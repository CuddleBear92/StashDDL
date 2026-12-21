import { NetworkPause } from "../components/NetworkPause";
import { LoginStatusRing, type LoginStatuses } from "../components/LoginStatus";
import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import argonautLogo from "../assets/argonaut-logo.webp";
import { AboutDialog } from "../components/AboutDialog";
import { BuildActivity, useBuildActivity } from "../components/BuildTracker";
import { DownloadHistory } from "../components/DownloadHistory";
import { StatusJobs } from "../components/StatusPanel";
import { api, type ActivityJob, type Progress, type StatusSnapshot } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes } from "../lib/media";
import { formatRate, useStatusSnapshot, appVersionQuery, buildChannelQuery, diskUsageQuery, storageInfoQuery } from "../lib/status";
import { useCurrentSite } from "../lib/site";

import { SavedFileGrid, SavedSiteFilter, useSavedFileRefresh } from "../components/SavedFileGallery";
import { usePersistent } from "../lib/usePersistent";

const ACTIVE_KEY = ["downloads", "home-active"];
const HOME_PANELS = [
  { key: "active", label: "Active downloads" },
  { key: "activity", label: "Activity" },
  { key: "graph", label: "Download graph" },
] as const;

function Metric({ label, value }: { label: string; value?: string | number | null }) {
  return <div><dt>{label}</dt><dd>{typeof value === "number" ? value.toLocaleString() : value ?? "—"}</dd></div>;
}

function HomeActivity({ jobs, db, trackBuilds }: {
  jobs?: ActivityJob[];
  db?: StatusSnapshot["db"];
  trackBuilds: boolean;
}) {
  const builds = useBuildActivity(trackBuilds);
  return (
    <section className="card home-activity" aria-labelledby="home-activity-title">
      <h2 id="home-activity-title">Activity</h2>
      {db && (db.held.length > 0 || db.waiting > 0) && (
        <div>
          <div className="status-line warn-text">
            <span className="status-dot-mini db" />
            <span>Database busy{db.waiting > 0 && ` · ${db.waiting} waiting`}</span>
          </div>
          {db.held.map((h, i) => (
            <div key={i} className="status-line warn-text" title={h.at}>{h.area}: held {h.secs.toFixed(1)} s</div>
          ))}
        </div>
      )}
      {!!jobs?.length && <StatusJobs jobs={jobs} />}
      <BuildActivity {...builds} />
      {!jobs?.length && !builds.building.length && <div className="muted small">{jobs ? "No background jobs running." : "Activity unavailable."}</div>}
    </section>
  );
}

function HomeDownloads({ active, bits }: { active: number; bits: boolean }) {
  const qc = useQueryClient();
  const running = useQuery({
    queryKey: ACTIVE_KEY,
    queryFn: () => api.downloads("active"),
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
  return (
    <section className="card home-downloads" aria-labelledby="home-downloads-title">
      <div className="row between gap wrap">
        <h2 id="home-downloads-title">Active downloads</h2>
        <Link className="link small" to="/downloads">View downloads</Link>
      </div>
      {rows?.length ? (
        <ul className="home-active-list" tabIndex={0} aria-label="Running downloads">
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
      ) : (
        <div className="muted small">
          {active === 0 ? "No active downloads." : running.isError ? "Couldn’t read active downloads." : running.isPending ? "Loading active downloads…" : "No active downloads to show."}
        </div>
      )}
    </section>
  );
}

function RecentSavedFiles({ rows }: { rows: number }) {
  const size = useRef<HTMLElement>(null);
  const [columns, setColumns] = useState(0);
  const [site, setSite] = usePersistent("recentSavedSite", "all");
  useSavedFileRefresh("recentSavedFiles");
  useEffect(() => {
    const box = size.current;
    if (!box) return;
    const fit = () => {
      const style = getComputedStyle(box);
      const width = box.clientWidth - (parseFloat(style.paddingLeft) || 0) - (parseFloat(style.paddingRight) || 0);
      setColumns(Math.max(1, Math.min(24, Math.floor((width + 8) / 136))));
    };
    const observer = new ResizeObserver(fit);
    observer.observe(box);
    fit();
    return () => observer.disconnect();
  }, []);
  const limit = rows * columns;
  const files = useQuery({
    queryKey: ["recentSavedFiles", site, limit],
    queryFn: () => api.savedFileGallery(site, null, limit),
    enabled: columns > 0,
    placeholderData: (previous, query) => query?.queryKey[1] === site ? previous : undefined,
  });
  const allPath = "/library?" + new URLSearchParams({ tab: "files", ...(site === "all" ? {} : { fileSite: site }) });
  return (
    <section ref={size} className="card home-recent" aria-labelledby="home-recent-title">
      <div className="row between gap wrap">
        <h2 id="home-recent-title">Recently downloaded</h2>
        <div className="row gap wrap">
          <SavedSiteFilter site={site} onChange={setSite} />
          <Link className="link small" to={allPath}>View all</Link>
        </div>
      </div>
      {files.isError ? <p className="error">{String(files.error)}</p>
        : files.isPending ? <p className="muted">Loading saved files…</p>
        : files.data.items.length ? <SavedFileGrid key={site} files={files.data.items.slice(0, limit)} columns={columns} />
        : <p className="muted">No saved files for this source.</p>}
    </section>
  );
}

export function HomePage({ signIns }: { signIns: LoginStatuses }) {
  const about = useRef<HTMLDialogElement>(null);
  const logo = useRef<HTMLDialogElement>(null);
  const { site } = useCurrentSite();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings }).data;
  const [savedRows, setRecentRows] = usePersistent("recentSavedRows", 1);
  const recentRows = [0, 1, 2, 3].includes(savedRows) ? savedRows : 1;
  const [panels, setPanels] = usePersistent<Partial<Record<(typeof HOME_PANELS)[number]["key"], boolean>>>("homePanels", {});
  const status = useStatusSnapshot(false).data;
  const downloads = useQuery({ queryKey: ["dlSummary"], queryFn: api.downloadSummary, enabled: false }).data;
  const disk = useQuery(diskUsageQuery).data;
  const storage = useQuery(storageInfoQuery).data;
  const version = useQuery(appVersionQuery).data;
  const channel = useQuery(buildChannelQuery).data;
  const bits = settings?.statusBits ?? false;
  const usage = settings?.statusSystem ? status?.usage : null;

  return (
    <div className="page home-page">
      <header className="home-intro">
        <button type="button" className="home-logo-button" aria-label="View The Argonaut logo" aria-haspopup="dialog" onClick={() => logo.current?.showModal()}>
          <img src={argonautLogo} alt="" width="1200" height="800" />
        </button>
        <div>
          <h1>Welcome to <span className="home-wordmark">The Argonaut</span></h1>
          <p className="muted">Browse, pick up your downloads, or watch what the app is doing.</p>
          <div className="row gap wrap">
            <Link className="btn primary" to={`/browse/${site}`}>Browse creators</Link>
            <Link className="btn" to="/library">Downloaded</Link>
            <Link className="btn" to="/downloads">Downloads</Link>
            <Link className="btn ghost" to="/settings#accounts">Account settings</Link>
            <button className="btn ghost" type="button" aria-haspopup="dialog" onClick={() => about.current?.showModal()}>About</button>
            <button className="btn ghost" type="button" title="Home settings" aria-label="Home settings" aria-haspopup="dialog" popoverTarget="home-settings">
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M9.7 3h4.6l.5 2.3 1.7 1 2.3-.7 2.3 4-1.7 1.6v1.9l1.7 1.6-2.3 4-2.3-.7-1.7 1-.5 2.3H9.7l-.5-2.3-1.7-1-2.3.7-2.3-4 1.7-1.6v-1.9L2.9 9.6l2.3-4 2.3.7 1.7-1L9.7 3Z" />
                <circle cx="12" cy="12" r="3" />
              </svg>
            </button>
          </div>
        </div>
      </header>
      <section id="home-settings" className="home-settings-drawer" popover="auto" role="dialog" aria-labelledby="home-settings-title">
        <div className="row between gap">
          <h2 id="home-settings-title">Home settings</h2>
          <button className="icon-btn" type="button" aria-label="Close Home settings" popoverTarget="home-settings" popoverTargetAction="hide">×</button>
        </div>
        <p className="muted small">Changes apply immediately and only affect Home.</p>
        <label className="row between gap">Recently downloaded rows
          <select value={recentRows} onChange={(e) => setRecentRows(Number(e.target.value))}>
            <option value="0">Off</option><option value="1">1</option><option value="2">2</option><option value="3">3</option>
          </select>
        </label>
        <fieldset>
          <legend>Show on Home</legend>
          {HOME_PANELS.map(({ key, label }) => (
            <label className="row gap" key={key}>
              <input type="checkbox" checked={panels?.[key] !== false}
                onChange={(e) => setPanels({ ...panels, [key]: e.target.checked })} />
              {label}
            </label>
          ))}
        </fieldset>
      </section>
      <dialog ref={logo} className="home-logo-dialog" aria-label="The Argonaut logo" onClick={(e) => {
        if (e.target === e.currentTarget) e.currentTarget.close();
      }}>
        <button type="button" className="icon-btn" aria-label="Close logo viewer" onClick={() => logo.current?.close()}>×</button>
        <img src={argonautLogo} width="1200" height="800" loading="lazy" alt="The Argonaut logo" />
      </dialog>
      <AboutDialog dialogRef={about} version={version} channel={channel} />
      <div className="home-dashboard">
        <div className="home-dashboard-main">
          <section className="card home-overview" aria-labelledby="home-overview-title">
            <div className="row between gap wrap">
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
            {panels?.graph !== false && <DownloadHistory bits={bits} />}
          </section>
          {panels?.activity !== false && <HomeActivity jobs={status?.jobs} db={status?.db} trackBuilds={settings?.autoCheckUpdates ?? false} />}
        </div>
        {panels?.active !== false && <HomeDownloads active={downloads?.active ?? 0} bits={bits} />}
      </div>
      {recentRows > 0 && <RecentSavedFiles rows={recentRows} />}
    </div>
  );
}
