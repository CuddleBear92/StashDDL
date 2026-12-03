import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type UpdateInfo } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes } from "../lib/media";
import { notify } from "./Toasts";
import { INSTALL_EVENT } from "./BuildTracker";

type Phase = "idle" | "downloading" | "waiting" | "installing";

/**
 * Offers a new release and runs the update: download it, hold the queue so
 * no new files start, let the running downloads finish, then install.
 */
export function UpdateBanner() {
  const qc = useQueryClient();
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const update = useQuery({
    queryKey: ["update"],
    queryFn: api.checkUpdate,
    enabled: settings.data?.autoCheckUpdates ?? false,
    staleTime: 6 * 3600_000,
    refetchInterval: 6 * 3600_000,
    retry: false,
  });
  const [progress, setProgress] = useState<{ downloaded: number; total: number | null } | null>(null);
  const [phase, setPhase] = useState<{ phase: Phase; active: number }>({ phase: "idle", active: 0 });
  useTauriEvent<{ downloaded: number; total: number | null }>("update-progress", setProgress);
  useTauriEvent<{ phase: Phase; active: number }>("update-state", setPhase);
  const install = useMutation({
    mutationFn: api.installUpdate,
    onError: (e) => {
      setProgress(null);
      if (!String(e).includes("cancelled")) notify(String(e), "err");
    },
  });
  // "Install as soon as it's ready" on a build in progress.
  const startInstall = useRef(() => {});
  startInstall.current = () => {
    // Read the cache: the tracker has just stored the update there, and this
    // component may not have re-rendered with it yet.
    const u = qc.getQueryData<UpdateInfo>(["update"]);
    if (u?.available && u.kind !== "manual" && !install.isPending) install.mutate();
  };
  useEffect(() => {
    const on = () => startInstall.current();
    window.addEventListener(INSTALL_EVENT, on);
    return () => window.removeEventListener(INSTALL_EVENT, on);
  }, []);
  const u = update.data;
  if (!u?.available) return null;

  const running = install.isPending;
  return (
    <div className="update-banner">
      <div>
        <b>{phase.phase === "waiting" ? "Update ready" : "Update available"}</b>
        <div className="small muted">
          v{u.currentVersion} → v{u.version}
        </div>
      </div>
      {running && phase.phase === "waiting" ? (
        <>
          <div className="small">
            Waiting for {phase.active} download{phase.active === 1 ? "" : "s"} to finish. New downloads are on hold.
          </div>
          <div className="row gap wrap">
            <button className="btn small primary" title="Interrupted downloads resume after the restart" onClick={() => api.updateInstallNow()}>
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
      ) : u.kind === "manual" ? (
        <button className="btn small primary" onClick={() => openUrl(u.releaseUrl)}>
          Download ↗
        </button>
      ) : (
        <div className="row gap">
          <button
            className="btn small primary"
            title="Downloads the update, lets running downloads finish, then restarts"
            onClick={() => install.mutate()}
          >
            Install &amp; restart
          </button>
          <button className="link small" onClick={() => openUrl(u.releaseUrl)}>
            What's new
          </button>
        </div>
      )}
    </div>
  );
}
