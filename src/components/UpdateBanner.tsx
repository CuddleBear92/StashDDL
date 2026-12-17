import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes } from "../lib/media";
import { notify } from "./Toasts";
import { useInstallUpdate, usePendingUpdates } from "../lib/installUpdate";
import { useNetworkPause } from "./NetworkPause";
import { ChangelogOverlay } from "./ChangelogOverlay";

type Phase = "idle" | "downloading" | "waiting" | "moving" | "backup" | "installing";
type UpdateState = { phase: Phase; active: number; backupAttempt?: number | null };

/**
 * Offers a new release and runs the update: download it, hold the queue so
 * no new files start, let the running downloads finish, then install.
 */
export function UpdateBanner() {
  const { state: network, pausing } = useNetworkPause();
  const paused = network?.paused !== false || pausing;
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  // The sidebar owns Actions polling; use its cached run status to check
  // the platform updater sooner while a release could appear.
  const builds = useQuery({ queryKey: ["buildStatus"], queryFn: api.buildStatus, enabled: false }).data;
  const update = useQuery({
    queryKey: ["update"],
    queryFn: api.checkUpdate,
    enabled: !paused && (settings.data?.autoCheckUpdates ?? false),
    staleTime: 6 * 3600_000,
    refetchInterval: (query) => {
      const offer = query.state.data;
      const version = offer?.available && offer.version ? Number(offer.version.split(".").pop()) : 0;
      return builds?.building.some((run) => run.status === "in_progress" && run.number > version)
        ? 60_000 : 6 * 3600_000;
    },
    retry: false,
  });
  const [progress, setProgress] = useState<{ downloaded: number; total: number | null } | null>(null);
  const [phase, setPhase] = useState<UpdateState>({ phase: "idle", active: 0 });
  const [changelog, setChangelog] = useState(false);
  useTauriEvent<{ downloaded: number; total: number | null }>("update-progress", setProgress);
  useTauriEvent<UpdateState>("update-state", (state) => {
    setPhase(state);
    if (state.phase === "idle" || state.phase === "downloading") setProgress(null);
  });
  const skipBackup = useMutation({
    mutationFn: api.updateSkipBackup,
    onError: (e) => notify(String(e), "err"),
  });
  const install = useInstallUpdate();
  const pending = usePendingUpdates();
  const running = install.isPending || pending.length > 0;
  // "Install new versions as soon as they're ready" (Settings, and the
  // build bar): start the update once per version found.
  const started = useRef<string | null>(null);
  const auto = settings.data?.autoInstallUpdates ?? false;
  const found = update.data;
  useEffect(() => {
    if (paused || !auto || !found?.available || found.kind === "manual" || !found.version) return;
    if (started.current === found.version || running) return;
    started.current = found.version;
    install.mutate(undefined);
  }, [paused, auto, found?.available, found?.version, found?.kind, running]);
  const u = update.data;
  const picked = pending.find((v) => v !== undefined);
  if (!u?.available && !running) return null;
  const backupAttempt = phase.phase === "backup" ? phase.backupAttempt : null;
  const stoppingBackup = backupAttempt != null && skipBackup.variables === backupAttempt
    && (skipBackup.isPending || skipBackup.data === true);
  return (
    <div className="update-banner">
      <div>
        <b>{phase.phase === "waiting" || phase.phase === "moving" ? "Update ready" : running ? "Updating" : "Update available"}</b>
        <div className="small muted">
          {u?.currentVersion ? `v${u.currentVersion} → ` : ""}v{picked ?? u?.version ?? "…"}
          {!picked && u?.downgrade ? " (stable)" : ""}
        </div>
      </div>
      {running && phase.phase === "moving" ? (
        <>
          <div className="small">
            <span className="spinner" /> Ready to install once your downloads are rearranged into the new folders (see
            Settings). An update never interrupts that.
          </div>
          <div className="row gap wrap">
            <button className="btn small" onClick={() => api.updateCancel()}>
              Cancel
            </button>
          </div>
        </>
      ) : running && phase.phase === "waiting" ? (
        <>
          <div className="small">
            Waiting for running downloads and booru cache work to finish. New downloads are on hold.
          </div>
          <div className="row gap wrap">
            <button className="btn small primary" disabled={phase.active === 0} title="Interrupt downloads, but still wait for cache work"  onClick={() => api.updateInstallNow()}>
              Install now
            </button>
            <button className="btn small" onClick={() => api.updateCancel()}>
              Cancel
            </button>
          </div>
        </>
      ) : running && backupAttempt != null ? (
        <div className="row gap wrap small">
          <span><span className="spinner" /> {stoppingBackup ? "Stopping the database backup…" : `Backing up the database… ${phase.active}%`}</span>
          {!stoppingBackup && (
            <button
              className="btn small"
              title="Install this update without a new database backup. Future updates still back up as usual."
              onClick={() => skipBackup.mutate(backupAttempt)}
            >
              Skip database backup
            </button>
          )}
        </div>
      ) : running ? (
        <div className="small">
          <span className="spinner" />{" "}
          {phase.phase === "installing"
            ? "Installing…"
            : phase.phase === "backup"
              ? `Backing up the database… ${phase.active}%`
            : progress
              ? `Downloading ${formatBytes(progress.downloaded)}${progress.total ? ` / ${formatBytes(progress.total)}` : ""}`
              : "Starting…"}
        </div>
      ) : u?.kind === "manual" ? (
        <button className="btn small primary" onClick={() => openUrl(u.releaseUrl)}>
          Download ↗
        </button>
      ) : (
        <div className="row gap">
          <button
            className="btn small primary"
            title="Downloads the update, lets running downloads finish, then restarts"
            onClick={() => install.mutate(undefined)}
          >
            Install &amp; restart
          </button>
          <button className="link small" title="What the versions since the installed one bring" onClick={() => setChangelog(true)}>
            What's new
          </button>
          {changelog && <ChangelogOverlay current={u?.currentVersion} onlyNew onClose={() => setChangelog(false)} />}
        </div>
      )}
    </div>
  );
}
