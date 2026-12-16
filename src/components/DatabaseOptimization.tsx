import { useEffect, useId, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQuery } from "@tanstack/react-query";
import { formatBytes } from "../lib/media";
import type { ActivityJob } from "../lib/api";
import { StashMascot } from "./StashMascot";
import { notify } from "./Toasts";

type Layout = { bytes: number; optimized: boolean };
export type OptimizationProgress = { job: ActivityJob | null; error: string | null };

const notice = "stashddl.databaseOptimizationNotice.v1";
const day = 24 * 60 * 60 * 1000;
const threshold = 1024 ** 3;
const layout = () => invoke<Layout>("database_optimization_status");
export const maintenanceProgress = () => invoke<OptimizationProgress | null>("database_optimization_progress");

async function start() {
  try {
    await invoke("database_optimization_start");
  } catch (e) {
    notify(String(e), "err");
  }
}

function OptimizeDatabaseAction({ bytes, label, onStart }: { bytes: number; label: string; onStart?: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const id = useId();
  const [starting, setStarting] = useState(false);
  return <>
    <button type="button" className="btn small" onClick={() => dialog.current?.showModal()}>{label}</button>
    <dialog ref={dialog} className="optimization-confirm" aria-labelledby={id} aria-describedby={`${id}-intro`} onCancel={(e) => { if (starting) e.preventDefault(); }}>
      <header className="row between gap wrap">
        <span className="optimization-confirm-kicker">Database maintenance</span>
        <span className="badge">{formatBytes(bytes)} database</span>
      </header>
      <h2 id={id}>Optimize your database?</h2>
      <p id={`${id}-intro`}>StashDDL will restart and make a backup before changing the database.</p>
      <ul>
        <li><strong>Offline while it runs.</strong> The app is locked until the database is ready.</li>
        <li><strong>Uses temporary disk space.</strong> The original stays in place until the new copy passes its checks.</li>
      </ul>
      <aside className="optimization-confirm-note">
        <strong>{bytes >= threshold ? "Allow time for large databases" : "The app reopens when it’s done"}</strong>
        <p>{bytes >= threshold
          ? "A 12 GB test took about 2 hours 20 minutes to optimize, plus backup time. Your time will vary."
          : "Small databases may finish quickly and save little space."}</p>
      </aside>
      <footer className="row end gap wrap">
        <button type="button" className="btn" disabled={starting} onClick={() => dialog.current?.close()}>Cancel</button>
        <button type="button" className="btn primary" disabled={starting} onClick={async () => {
          setStarting(true);
          await start();
          dialog.current?.close();
          onStart?.();
          setStarting(false);
        }}>Back up and optimize</button>
      </footer>
    </dialog>
  </>;
}

function rememberOffer() {
  try {
    localStorage.setItem(notice, String(Date.now()));
  } catch {
    // The current session can still dismiss the banner.
  }
}

export function DatabaseOptimizationOffer() {
  const { data } = useQuery({ queryKey: ["database-optimization"], queryFn: layout, retry: false });
  const [hidden, setHidden] = useState(() => {
    try {
      const last = Number(localStorage.getItem(notice)) || 0;
      return Date.now() - last < day;
    } catch {
      return false;
    }
  });
  const show = !hidden && !!data && !data.optimized && data.bytes >= threshold;
  useEffect(() => {
    if (show) rememberOffer();
  }, [show]);
  if (!show) return null;
  const dismiss = () => {
    rememberOffer();
    setHidden(true);
  };
  return <aside className="optimization-offer card" role="region" aria-label="Optimize database">
    <strong>Make your database smaller</strong>
    <p className="small">Optimize stored data to reclaim disk space. StashDDL backs up your database first.</p>
    <div className="row gap">
      <OptimizeDatabaseAction bytes={data.bytes} label="Review and optimize…" onStart={dismiss} />
      <button className="btn small" onClick={dismiss}>Not now</button>
    </div>
  </aside>;
}

export function DatabaseLayoutLabel({ optimized }: { optimized?: boolean | null }) {
  if (optimized === true) return <strong className="ok"><span aria-hidden="true">✓ </span>Optimized</strong>;
  return <span className="muted">{optimized === false ? "Unoptimized" : "Unknown"}</span>;
}

export function OptimizeDatabaseButton() {
  const { data } = useQuery({ queryKey: ["database-optimization"], queryFn: layout, retry: false });
  if (!data) return null;
  return <div className="row gap wrap"><span>Current database: <DatabaseLayoutLabel optimized={data.optimized} /></span>
    {!data.optimized && <OptimizeDatabaseAction bytes={data.bytes} label="Optimize database…" />}</div>;
}

function time(seconds: number) {
  const minutes = Math.ceil(seconds / 60);
  return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

const phases = [
  ["Checking disk space", 1],
  ["Backing up the original database", 1],
  ["Making a consistent copy", 2],
  ["Packing repeat URLs", 3],
  ["Packing the tag dictionary", 3],
  ["Packing repeated mirror links and hashes", 3],
  ["Repacking mirror post storage", 3],
  ["Repacking cached HTTP response storage", 3],
  ["Reclaiming disk space and checking the copy", 4],
  ["Activating the verified copy", 5],
] as const;

export function DatabaseOptimizationScreen({ initial }: { initial: OptimizationProgress }) {
  const [status, setStatus] = useState(initial);
  const [started] = useState(() => Date.now());
  const [sample, setSample] = useState<{ phase: string; at: number; done: number }>();
  useEffect(() => {
    let active = true;
    const timer = window.setInterval(() => {
      maintenanceProgress().then((s) => { if (active && s) setStatus(s); }).catch(() => {});
    }, 1000);
    return () => { active = false; window.clearInterval(timer); };
  }, []);
  const job = status.job;
  const phase = job?.detail || "Preparing maintenance";
  const done = job?.done ?? 0;
  useEffect(() => { setSample({ phase, at: Date.now(), done }); }, [phase]);
  const total = job?.total ?? 0;
  const step = phases.find(([name]) => name === phase)?.[1];
  const dt = (Date.now() - (sample?.at ?? Date.now())) / 1000;
  const eta = sample?.phase === phase && total > done && done > sample.done && dt >= 15
    ? (total - done) * dt / (done - sample.done) : null;
  return <main className="optimization-screen">
    <section className="card" aria-labelledby="optimization-title">
      <div className="row" style={{ justifyContent: "center" }}>
        <StashMascot mood={status.error ? "disappointed" : step === 5 ? "finishing" : "waiting"} />
      </div>
      <h1 id="optimization-title">{status.error ? "Optimization didn’t finish" : "Optimizing database"}</h1>
      {status.error ? <>
        <p role="alert">{status.error}</p>
        <p className="muted">The original database was kept.</p>
        <button className="btn" onClick={() => void invoke("database_optimization_leave")}>Reopen StashDDL</button>
      </> : <>
        <p className="muted">StashDDL is locked and offline until this finishes. Your original database is backed up before a verified copy replaces it.</p>
        <p aria-live="polite">{step ? `Step ${step} of 5 · ` : ""}{phase}</p>
        <progress aria-label="Current optimization step" max={total || 1} value={total > 0 ? done : undefined} />
        <p className="muted small">{total > 0 ? `${Math.min(100, Math.floor(done / total * 100))}% of this step · ` : ""}Elapsed: {time((Date.now() - started) / 1000)}{eta != null ? ` · About ${time(eta)} left in this step` : ""}</p>
      </>}
    </section>
  </main>;
}
