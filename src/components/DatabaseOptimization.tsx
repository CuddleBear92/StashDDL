import { useEffect, useId, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQuery } from "@tanstack/react-query";
import { formatBytes } from "../lib/media";
import type { ActivityJob } from "../lib/api";
import { StashMascot } from "./StashMascot";

type Layout = { bytes: number; optimized: boolean };
export type OptimizationProgress = { job: ActivityJob | null; error: string | null; mode?: "optimize" | "backup"; sanitize?: boolean; canChoose?: boolean };

const notice = "stashddl.databaseOptimizationNotice.v1";
const day = 24 * 60 * 60 * 1000;
const threshold = 1024 ** 3;
const layout = () => invoke<Layout>("database_optimization_status");
export const maintenanceProgress = () => invoke<OptimizationProgress | null>("database_optimization_progress");

function OptimizeDatabaseAction({ bytes, onDismiss }: { bytes: number; onDismiss?: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const id = useId();
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState("");
  const startup = !!onDismiss;
  useEffect(() => {
    if (startup && dialog.current && !dialog.current.open) {
      dialog.current.showModal();
      rememberOffer();
    }
  }, [startup]);
  const close = () => {
    dialog.current?.close();
    setError("");
    onDismiss?.();
  };
  return <>
    {!startup && <button type="button" className="btn small" onClick={() => dialog.current?.showModal()}>Optimize database…</button>}
    <dialog ref={dialog} className="optimization-confirm" aria-labelledby={id} aria-describedby={`${id}-intro`} onCancel={(e) => {
      e.preventDefault();
      if (!starting) close();
    }}>
      <header className="row between gap wrap">
        <span className="optimization-confirm-kicker">Database maintenance</span>
        <span className="badge">{formatBytes(bytes)} database</span>
      </header>
      <h2 id={id}>Optimize your database?</h2>
      <p id={`${id}-intro`}>{startup && "Reclaim disk space by optimizing your database. "}The Argonaut will restart and make a backup before changing the database.</p>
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
      {error && <p role="alert">{error}</p>}
      <footer className="row end gap wrap">
        <button type="button" className="btn" disabled={starting} onClick={close}>{startup ? "Not now" : "Cancel"}</button>
        <button type="button" className="btn primary" disabled={starting} onClick={async () => {
          setStarting(true);
          setError("");
          try {
            await invoke("database_optimization_start");
            close();
          } catch (e) {
            setError(String(e));
          } finally {
            setStarting(false);
          }
        }}>Back up and optimize</button>
      </footer>
    </dialog>
  </>;
}

function rememberOffer() {
  try {
    localStorage.setItem(notice, String(Date.now()));
  } catch {
    // The current session can still dismiss the reminder.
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
  if (hidden || !data || data.optimized || data.bytes < threshold) return null;
  return <OptimizeDatabaseAction bytes={data.bytes} onDismiss={() => {
    rememberOffer();
    setHidden(true);
  }} />;
}

export function DatabaseLayoutLabel({ optimized }: { optimized?: boolean | null }) {
  if (optimized === true) return <strong className="ok"><span aria-hidden="true">✓ </span>Optimized</strong>;
  return <span className="muted">{optimized === false ? "Unoptimized" : "Unknown"}</span>;
}

export function OptimizeDatabaseButton() {
  const { data } = useQuery({ queryKey: ["database-optimization"], queryFn: layout, retry: false });
  if (!data) return null;
  return <div className="row gap wrap"><span>Current database: <DatabaseLayoutLabel optimized={data.optimized} /></span>
    {!data.optimized && <OptimizeDatabaseAction bytes={data.bytes} />}</div>;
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
  const backup = status.mode === "backup";
  const [choice, setChoice] = useState<"skip" | "cancel" | null>(null);
  const choose = async (next: "skip" | "cancel") => {
    setChoice(next);
    try { if (!await invoke<boolean>("update_maintenance_choose", { skip: next === "skip" })) setChoice(null); }
    catch { setChoice(null); }
  };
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
      <h1 id="optimization-title">{backup ? status.error ? "Update didn’t finish" : "Preparing database backup" : status.error ? "Optimization didn’t finish" : "Optimizing database"}</h1>
      {status.error ? <>
        <p role="alert">{status.error}</p>
        <p className="muted">The original database was kept.</p>
        <button className="btn" onClick={() => void invoke("database_optimization_leave")}>Reopen The Argonaut</button>
      </> : <>
        <p className="muted">{backup
          ? status.sanitize
            ? "Argonaut is offline while a detached, sanitized copy is made and compressed. This takes longer and requires more temporary storage."
            : "Argonaut is offline while the original database is compressed and verified, without making a temporary full copy. Keep this private rollback archive safe."
          : "The Argonaut is locked and offline until this finishes. Your original database is backed up before a verified copy replaces it."}</p>
        <p aria-live="polite">{step ? `Step ${step} of 5 · ` : ""}{phase}</p>
        <progress aria-label={backup ? "Database backup and verification" : "Current optimization step"} max={total || 1} value={total > 0 ? done : undefined} />
        <p className="muted small">{total > 0 ? `${Math.min(100, Math.floor(done / total * 100))}% ${backup ? "of backup" : "of this step"} · ` : ""}Elapsed: {time((Date.now() - started) / 1000)}{eta != null ? ` · About ${time(eta)} left in this step` : ""}</p>
        {backup && status.canChoose && <div className="row gap wrap" style={{ justifyContent: "center" }}>
          <button className="btn" disabled={choice === "cancel"} onClick={() => void choose("cancel")}>
            {choice === "cancel" ? "Cancelling…" : "Cancel update"}
          </button>
          <button className="btn" disabled={choice != null} onClick={() => {
            if (window.confirm("Install this update without a new rollback backup? Future updates will still back up normally.")) void choose("skip");
          }}> {choice === "skip" ? "Stopping backup…" : "Skip backup and install"}</button>
        </div>}

      </>}
    </section>
  </main>;
}
