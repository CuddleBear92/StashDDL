import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BuildRun, type BuildStatus } from "../lib/api";

function minutes(secs: number): string {
  const m = Math.max(1, Math.round(secs / 60));
  return `${m} min`;
}

// Skip versions already offered by the updater, even if the Actions
// list (read once a minute) still shows them as unfinished.
function useUnreleasedBuilds(status: BuildStatus | undefined) {
  const offered = useQuery({ queryKey: ["update"], queryFn: api.checkUpdate, enabled: false }).data;
  const version = offered?.available && offered.version ? Number(offered.version.split(".").pop()) : 0;
  return (status?.building ?? []).filter((r) => r.number > version);
}

function buildTiming(run: BuildRun, typical: number | null | undefined, now: number) {
  const running = run.status === "in_progress";
  const elapsed = running && run.startedAt > 0 ? Math.max(0, now - run.startedAt) : 0;
  const estimate = running && run.startedAt > 0 && typical && typical > 0 ? typical : null;
  const pct = estimate ? Math.min(95, (elapsed / estimate) * 100) : null;
  const left = estimate ? estimate - elapsed : null;
  return { running, elapsed, pct, left };
}

/** Home is a cache subscriber. Only the sidebar tracker fetches from GitHub. */
export function useBuildActivity(enabled: boolean) {
  const status = useQuery({ queryKey: ["buildStatus"], queryFn: api.buildStatus, enabled: false }).data;
  const building = useUnreleasedBuilds(status);
  return { building: enabled ? building : [], typical: status?.typicalSecs, platform: status?.platform };
}

export function BuildActivity({ building, typical, platform }: ReturnType<typeof useBuildActivity>) {
  const now = Date.now() / 1000;
  if (!building.length) return null;
  return (
    <ul className="home-build-list" aria-label="GitHub Actions release builds">
      {building.map((r) => {
        const { running, elapsed, pct, left } = buildTiming(r, typical, now);
        const state = running ? `${r.step || "Running"}${r.startedAt > 0 ? ` · ${minutes(elapsed)} elapsed` : ""}`
          : r.status === "pending" ? "Waiting for an earlier build" : "Queued · waiting for a runner";
        return (
          <li className="home-build" key={r.number}>
            <div className="home-build-name">
              <b>{platform ? `GitHub Actions · ${platform}` : "GitHub Actions"}</b>{" "}
              <button type="button" className="link" title="Open this run on GitHub" onClick={() => openUrl(r.url)}>v{r.version}</button>
              {r.title && <span className="muted ellipsis" title={r.title}> · {r.title}</span>}
            </div>
            <div className="home-build-state small muted">
              {state}{left != null && (left > 30 ? ` · about ${minutes(left)} left` : " · nearing typical build time")}
            </div>
            {running && <progress aria-label={`Estimated progress for v${r.version}`} max={100} value={pct ?? undefined} />}
          </li>
        );
      })}
    </ul>
  );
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

  const building = useUnreleasedBuilds(status.data);
  if (!enabled || building.length === 0) return null;
  // Follow the build that's actually running; newer ones wait for it (and
  // the newest queued one replaces any in between).
  const run = building.find((r) => r.status === "in_progress") ?? building[building.length - 1];
  const after = building[building.length - 1];
  const next = after.number > run.number ? after : null;
  const { running, elapsed, pct, left } = buildTiming(run, status.data?.typicalSecs, now);
  const platform = status.data?.platform;
  const when = !running
    ? "waiting"
    : left == null
      ? run.step || `${minutes(elapsed)} so far`
      : left > 30
        ? `~${minutes(left)} left`
        : "almost done";
  return (
    <div
      className="build-tracker status-line"
      title={[
        `Building v${run.version}${platform ? ` for ${platform}` : ""}: ${run.title}`,
        run.step,
        !running ? "Waiting for a build machine" : left == null ? `${minutes(elapsed)} so far` : left > 30 ? `About ${minutes(left)} left` : "Almost done…",
        next ? `v${next.version} is queued after it` : "",
        "Click for the build on GitHub",
      ]
        .filter(Boolean)
        .join("\n")}
    >
      <div className={`build-fill${running ? "" : " paused"}`} style={{ width: `${running ? pct ?? 0 : 100}%` }} />
      <button className="build-text ellipsis" onClick={() => openUrl(run.url)}>
        <b>v{run.version}</b> {platform || "building"} · {when}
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
