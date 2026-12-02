import { useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes } from "../lib/media";
import { notify } from "./Toasts";

/** Checks for a new release on startup (if enabled) and offers to install it. */
export function UpdateBanner() {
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
  useTauriEvent<{ downloaded: number; total: number | null }>("update-progress", setProgress);
  const install = useMutation({
    mutationFn: api.installUpdate,
    onError: (e) => {
      setProgress(null);
      notify(String(e), "err");
    },
  });
  const u = update.data;
  if (!u?.available) return null;
  return (
    <div className="update-banner">
      <div>
        <b>Update available</b>
        <div className="small muted">
          v{u.currentVersion} → v{u.version}
        </div>
      </div>
      {install.isPending ? (
        <div className="small">
          <span className="spinner" /> {progress ? `${formatBytes(progress.downloaded)}${progress.total ? ` / ${formatBytes(progress.total)}` : ""}` : "Starting…"}
        </div>
      ) : u.kind === "manual" ? (
        <button className="btn small primary" onClick={() => openUrl(u.releaseUrl)}>
          Download ↗
        </button>
      ) : (
        <div className="row gap">
          <button className="btn small primary" onClick={() => install.mutate()}>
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
