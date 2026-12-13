import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BuildRun } from "../lib/api";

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
  const armed = settings.data?.autoInstallUpdates ?? false;
  const setArmed = useMutation({
    mutationFn: async (on: boolean) => api.saveSettings({ ...(await api.settings()), autoInstallUpdates: on }),
    onSuccess: (v) => qc.setQueryData(["settings"], v),
  });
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
        // The update banner installs it when the setting is on.
        if (u.available) return;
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

  // A build the app already found as an update is out, even if GitHub's run
  // list (read once a minute) still calls it running.
  const offered = useQuery({ queryKey: ["update"], queryFn: api.checkUpdate, enabled: false }).data;
  const out = offered?.available && offered.version ? Number(offered.version.split(".").pop()) : 0;
  const building = (status.data?.building ?? []).filter((r) => r.number > out);
  if (!enabled || building.length === 0) return null;
  // Follow the build that's actually running; newer ones wait for it (and
  // the newest queued one replaces any in between).
  const run: BuildRun = building.find((r) => r.status === "in_progress") ?? building[building.length - 1];
  const after = building[building.length - 1];
  const next = after.number > run.number ? after : null;
  const typical = status.data?.typicalSecs ?? null;
  const running = run.status === "in_progress";
  const elapsed = running ? Math.max(0, now - run.startedAt) : 0;
  const pct = running && typical ? Math.min(95, (elapsed / typical) * 100) : 0;
  const left = running && typical ? typical - elapsed : null;

  const when = !running
    ? "waiting"
    : left == null
      ? `${minutes(elapsed)} so far`
      : left > 30
        ? `~${minutes(left)} left`
        : "almost done";
  return (
    <div
      className="build-tracker status-line"
      title={[
        `Building v${run.version}: ${run.title}`,
        !running ? "Waiting for a build machine" : left == null ? `${minutes(elapsed)} so far` : left > 30 ? `About ${minutes(left)} left` : "Almost done…",
        next ? `v${next.version} is queued after it` : "",
        "Click for the build on GitHub",
      ]
        .filter(Boolean)
        .join("\n")}
    >
      <div className={`build-fill${running ? "" : " paused"}`} style={{ width: `${running ? pct : 100}%` }} />
      <button className="build-text ellipsis" onClick={() => openUrl(run.url)}>
        <b>v{run.version}</b> building · {when}
        {next && ` · +v${next.version}`}
      </button>
      <input
        type="checkbox"
        title="Install as soon as it's ready"
        checked={armed}
        disabled={setArmed.isPending}
        onChange={(e) => setArmed.mutate(e.target.checked)}
      />
    </div>
  );
}
