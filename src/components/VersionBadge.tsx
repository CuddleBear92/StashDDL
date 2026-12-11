import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../lib/api";
import { notify } from "./Toasts";
import { ChangelogOverlay } from "./ChangelogOverlay";

const REPO_URL = "https://github.com/CuddleBear92/StashDDL";

/** App version in the sidebar. Click: the changelog. Right-click: check for updates. Middle-click: GitHub page. */
export function VersionBadge() {
  const qc = useQueryClient();
  const version = useQuery({ queryKey: ["appVersion"], queryFn: getVersion, staleTime: Infinity });
  const channel = useQuery({ queryKey: ["buildChannel"], queryFn: api.buildChannel, staleTime: Infinity });
  const [checking, setChecking] = useState(false);
  const [open, setOpen] = useState(false);

  const check = async () => {
    if (checking) return;
    setChecking(true);
    try {
      const u = await api.checkUpdate();
      // The sidebar update banner reads this and offers the install.
      qc.setQueryData(["update"], u);
      if (u.channel) {
        notify(`This is a test build (${u.channel}): it doesn't update itself.`);
        return;
      }
      notify(u.available ? `Version ${u.version} is available. Install it from the sidebar.` : `You're on the latest version (v${u.currentVersion}).`);
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setChecking(false);
    }
  };

  return (
    <>
    {open && <ChangelogOverlay current={version.data} onClose={() => setOpen(false)} />}
    <button
      className="version-badge"
      title="Click: what's new in each version · right-click: check for updates · middle-click: the GitHub page"
      onClick={() => setOpen(true)}
      onContextMenu={(e) => {
        e.preventDefault();
        void check();
      }}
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
      {channel.data && (
        <span
          className="version-channel"
          title={channel.data === "testing" ? "A testing build: it updates on the channel set in Settings → Updates" : "A test build: it never updates itself"}
        >
          {" "}
          {channel.data === "testing" ? "testing" : `${channel.data} test`}
        </span>
      )}
    </button>
    </>
  );
}
