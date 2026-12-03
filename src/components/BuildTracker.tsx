import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BuildRun } from "../lib/api";

/** Asks the update banner to start installing (see UpdateBanner). */
export const INSTALL_EVENT = "stashddl:install-update";

const ARMED_KEY = "installWhenReady";

function readArmed(): boolean {
  try {
    return localStorage.getItem(ARMED_KEY) === "1";
  } catch {
    return false;
  }
}

function writeArmed(on: boolean) {
  try {
    if (on) localStorage.setItem(ARMED_KEY, "1");
    else localStorage.removeItem(ARMED_KEY);
  } catch {
    /* not kept across restarts; fine */
  }
}

function minutes(secs: number): string {
  const m = Math.max(1, Math.round(secs / 60));
  return `${m} min`;
}

/**
 * A release being built on GitHub: which version, how far along (from how
 * long builds usually take), and "Install when ready", which installs it
 * as soon as it's published.
 */
export function BuildTracker() {
  const qc = useQueryClient();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const enabled = settings.data?.autoCheckUpdates ?? false;
  const status = useQuery({
    queryKey: ["buildStatus"],
    queryFn: api.buildStatus,
    enabled,
    refetchInterval: 60_000,
    retry: false,
  });
  const [armed, setArmed] = useState(readArmed);
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    const t = window.setInterval(() => setNow(Date.now() / 1000), 5000);
    return () => window.clearInterval(t);
  }, []);

  // A build just got published: look for the update straight away (instead
  // of at the next 6-hourly check), and install it if asked to.
  const newest = status.data?.published.at(-1)?.number;
  const seen = useRef<number | undefined>(undefined);
  useEffect(() => {
    if (newest == null || newest === seen.current) return;
    seen.current = newest;
    let tries = 0;
    let stop = false;
    const look = async () => {
      if (stop) return;
      try {
        const u = await api.checkUpdate();
        qc.setQueryData(["update"], u);
        if (u.available) {
          if (readArmed()) {
            writeArmed(false);
            setArmed(false);
            window.dispatchEvent(new Event(INSTALL_EVENT));
          }
          return;
        }
      } catch {
        /* try again below */
      }
      // The release's update file can take a moment to show up.
      if (++tries < 6) window.setTimeout(look, 30_000);
    };
    void look();
    return () => {
      stop = true;
    };
  }, [newest]);

  const building = status.data?.building ?? [];
  if (!enabled || building.length === 0) return null;
  const run: BuildRun = building[building.length - 1];
  const typical = status.data?.typicalSecs ?? null;
  const running = run.status === "in_progress";
  const elapsed = running ? Math.max(0, now - run.startedAt) : 0;
  const pct = running && typical ? Math.min(95, (elapsed / typical) * 100) : 0;
  const left = running && typical ? typical - elapsed : null;
  const toggle = () => {
    writeArmed(!armed);
    setArmed(!armed);
  };

  return (
    <div className="build-tracker" title={run.title}>
      <div className="row between gap">
        <b className="small">Building v{run.version}</b>
        <button className="link small" onClick={() => openUrl(run.url)}>
          details ↗
        </button>
      </div>
      <div className="small muted ellipsis">{run.title}</div>
      <div className="bar">
        <div className={`bar-fill${running ? "" : " paused"}`} style={{ width: `${running ? pct : 100}%` }} />
      </div>
      <div className="small muted">
        {!running
          ? building.length > 1
            ? `Waiting for v${building[0].version} to finish building`
            : "Waiting for a build machine"
          : left == null
            ? `${minutes(elapsed)} so far`
            : left > 30
              ? `About ${minutes(left)} left`
              : "Almost done…"}
      </div>
      <label className="check small">
        <input type="checkbox" checked={armed} onChange={toggle} />
        Install as soon as it's ready
      </label>
    </div>
  );
}
