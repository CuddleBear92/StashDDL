import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../lib/api";
import { notify } from "./Toasts";

const REPO_URL = "https://github.com/CuddleBear92/StashDDL";

/** App version in the sidebar. Click: check for updates. Middle-click: GitHub page. */
export function VersionBadge() {
  const qc = useQueryClient();
  const version = useQuery({ queryKey: ["appVersion"], queryFn: getVersion, staleTime: Infinity });
  const [checking, setChecking] = useState(false);

  const check = async () => {
    if (checking) return;
    setChecking(true);
    try {
      const u = await api.checkUpdate();
      // The sidebar update banner reads this and offers the install.
      qc.setQueryData(["update"], u);
      notify(u.available ? `Version ${u.version} is available. Install it from the sidebar.` : `You're on the latest version (v${u.currentVersion}).`);
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setChecking(false);
    }
  };

  return (
    <button
      className="version-badge"
      title="Click to check for updates · middle-click to open the GitHub page"
      onClick={check}
      // Stop the middle-button autoscroll cursor; open the page on release.
      onMouseDown={(e) => e.button === 1 && e.preventDefault()}
      onAuxClick={(e) => {
        if (e.button === 1) {
          e.preventDefault();
          openUrl(REPO_URL);
        }
      }}
    >
      {checking ? <span className="spinner" /> : null} StashDDL v{version.data ?? "…"}
    </button>
  );
}
