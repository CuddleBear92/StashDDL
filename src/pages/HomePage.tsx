import { useQuery } from "@tanstack/react-query";
import { getVersion } from "@tauri-apps/api/app";
import { Link } from "react-router-dom";
import stashLogo from "../../docs/images/stashddl-logo.svg";
import stashWordmark from "../assets/stashddl-wordmark.svg";
import { SpeedGraph } from "../components/SpeedGraph";
import { StatusJobs } from "../components/StatusPanel";
import { api } from "../lib/api";
import { formatBytes } from "../lib/media";
import { formatRate, useStatusSnapshot } from "../lib/status";
import { useCurrentSite } from "../lib/site";

function Metric({ label, value }: { label: string; value?: string | number | null }) {
  return <div><dt>{label}</dt><dd>{typeof value === "number" ? value.toLocaleString() : value ?? "—"}</dd></div>;
}

export function HomePage() {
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
        <img src={stashLogo} alt="" width="330" height="220" />
        <div>
          <h1>Welcome to <img className="home-wordmark" src={stashWordmark} alt="StashDDL" width="1232" height="190" /></h1>
          <p className="muted">Browse, pick up your downloads, or watch what the app is doing.</p>
          <div className="row gap wrap">
            <Link className="btn primary" to={`/browse/${site}`}>Browse creators</Link>
            <Link className="btn" to="/library">Downloaded</Link>
            <Link className="btn" to="/downloads">Downloads</Link>
          </div>
        </div>
      </header>
      <div className="home-cards">
        <section className="card home-transfer" aria-labelledby="home-transfer-title">
          <h2 id="home-transfer-title">Network &amp; downloads</h2>
          <div className="home-transfer-metrics">
            <div>
              <h3>Network this session</h3>
              <dl className="home-metrics">
                <Metric label="Current" value={status && formatRate(status.net.rate, bits)} />
                <Metric label="Peak" value={status && formatRate(status.net.peak, bits)} />
                <Metric label="Data received" value={status && formatBytes(status.net.total)} />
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
          </div>
          {status && <SpeedGraph history={status.net.history} className="home-graph" />}
        </section>
        <section className="card">
          <h2>Library storage</h2>
          <dl className="home-metrics">
            <Metric label="Files in download folder" value={disk?.libraryFiles} />
            <Metric label="Library size" value={disk && formatBytes(disk.libraryBytes)} />
            <Metric label="Free on drive" value={disk?.free == null ? null : formatBytes(disk.free)} />
          </dl>
        </section>
        <section className="card">
          <h2>Client</h2>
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
        </section>
        <section className="card home-jobs">
          <h2>Background activity</h2>
          {status?.jobs.length
            ? <StatusJobs jobs={status.jobs} />
            : <p className="muted">{status ? "No background jobs running." : "Activity unavailable."}</p>}
        </section>
      </div>
    </div>
  );
}
