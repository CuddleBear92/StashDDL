import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes } from "../lib/media";
import { useInstallUpdate, usePendingUpdates } from "../lib/installUpdate";
import { useNetworkPause } from "./NetworkPause";
import { ChangelogOverlay } from "./ChangelogOverlay";

type Phase = "idle" | "downloading" | "waiting" | "moving" | "installing";
type UpdateState = { phase: Phase; active: number };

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
      return (builds?.releaseCheckNumber ?? 0) > version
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
  const install = useInstallUpdate();
  const pending = usePendingUpdates();
  const running = install.isPending || pending.length > 0;
  // "Install new versions as soon as they're ready" (Settings, and the
  // build bar): start the update once per version found.
  const started = useRef<string | null>(null);
  const auto = settings.data?.autoInstallUpdates ?? false;
  const found = update.data;
  useEffect(() => {
    if (paused || !auto || !found?.available || found.kind === "manual" || found.automaticDeferred || !found.version) return;
    if (started.current === found.version || running) return;
    started.current = found.version;
    install.mutate(undefined);
  }, [paused, auto, found?.available, found?.version, found?.kind, found?.automaticDeferred, running]);
  const u = update.data;
  const picked = pending.find((v) => v !== undefined);
  if (!u?.available && !running) return null;
  return (
    <div className="update-banner">
      <div>
        <b>{phase.phase === "waiting" || phase.phase === "moving" ? "Update ready" : running ? "Updating" : "Update available"}</b>
        <div className="small muted">
          {u?.currentVersion ? `v${u.currentVersion} → ` : ""}v{picked ?? u?.version ?? "…"}
          {!picked && u?.downgrade ? " (stable)" : ""}
          {!running && u?.automaticDeferred ? " · deferred" : ""}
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
      ) : running ? (
        <div className="small">
          <span className="spinner" />{" "}
          {phase.phase === "installing"
            ? "Installing…"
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
