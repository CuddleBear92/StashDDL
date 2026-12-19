import { PROJECT_REPO_URL } from "../lib/projectLinks";
import { buildChannelQuery } from "../lib/status";
import { useEffect, useState } from "react";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type Release } from "../lib/api";
import { formatDate } from "../lib/media";
import { useInstallUpdate, usePendingUpdates } from "../lib/installUpdate";

const PAGE = 50;

/** -1, 0 or 1 comparing "0.2.181" with "0.2.187". */
function cmp(a: string, b: string): number {
  const x = a.split(".").map((n) => parseInt(n, 10) || 0);
  const y = b.split(".").map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0);
    if (d) return Math.sign(d);
  }
  return 0;
}

/**
 * What each version brought (the releases' notes from GitHub), newest
 * first, with the installed version marked and the newer ones shown as not
 * installed yet. Opened from the version in the sidebar, and from the update
 * banner's What's new (`onlyNew`: from the installed version on).
 */
export function ChangelogOverlay({
  current,
  onClose,
  onlyNew: onlyNewAtStart = false,
}: {
  current: string | undefined;
  onClose: () => void;
  onlyNew?: boolean;
}) {
  const qc = useQueryClient();
  const q = useInfiniteQuery({
    queryKey: ["changelog"],
    queryFn: ({ pageParam }) => api.changelog(pageParam),
    initialPageParam: 1,
    getNextPageParam: (last, all) => (last.length >= PAGE ? all.length + 1 : undefined),
    staleTime: 2 * 60_000,
  });
  // Also refresh the latest-version offer in the sidebar.
  const update = useQuery({ queryKey: ["update"], queryFn: api.checkUpdate, staleTime: 0, refetchOnMount: "always", retry: false });
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const channel = useQuery(buildChannelQuery);
  const install = useInstallUpdate();
  const pending = usePendingUpdates().length > 0;
  const manual = settings.data?.autoInstallUpdates === false &&
    channel.isSuccess && (!channel.data || channel.data === "testing");
  const [onlyNew, setOnlyNew] = useState(onlyNewAtStart);
  useEffect(() => {
    const key = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [onClose]);

  const testing = settings.data?.updateChannel === "testing";
  // Testing builds are listed on the testing channel (and the one running).
  const all: Release[] = (q.data?.pages.flat() ?? []).filter((r) => testing || !r.prerelease || r.version === current);
  const newer = current ? all.filter((r) => cmp(r.version, current) > 0).length : 0;
  const shown = onlyNew && current ? all.filter((r) => cmp(r.version, current) >= 0) : all;

  return (
    <div className="dialog-backdrop" onClick={onClose}>
      <div className="dialog changelog" onClick={(e) => e.stopPropagation()}>
        <div className="dialog-head">
          <h3>What's new</h3>
          <button className="icon-btn" title="Close (Esc)" onClick={onClose}>
            ✕
          </button>
        </div>
        <div className="row gap wrap small">
          <span>
            Installed: <b>v{current ?? "…"}</b>
          </span>
          {update.data?.available ? (
            <span className="badge">v{update.data.version} is available</span>
          ) : update.data ? (
            <span className="muted">This is the latest version.</span>
          ) : null}
          {newer > 0 && (
            <span className="muted">
              {newer} newer release{newer === 1 ? "" : "s"} not installed yet
            </span>
          )}
          <label className="check" style={{ marginLeft: "auto" }}>
            <input type="checkbox" checked={onlyNew} onChange={(e) => setOnlyNew(e.target.checked)} />
            From the installed version on
          </label>
        </div>
        <div className="changelog-list">
          {q.isLoading && <div className="muted small">Loading the changelog from GitHub…</div>}
          {q.isError && (
            <div className="err small">
              {String(q.error)}{" "}
              <button className="link small" onClick={() => void qc.invalidateQueries({ queryKey: ["changelog"] })}>
                Try again
              </button>
            </div>
          )}
          {shown.map((r) => {
            const at = current ? cmp(r.version, current) : -1;
            const [title, ...rest] = r.notes.split("\n");
            return (
              <div key={r.version} className={`changelog-entry${at === 0 ? " current" : at > 0 ? " newer" : ""}`}>
                <div className="row gap wrap">
                  <b>v{r.version}</b>
                  {r.prerelease ? (
                    <span className="badge channel-testing" title="A testing build (from feature/testing)">testing</span>
                  ) : (
                    <span className="badge channel-stable" title="A release (from main): on both channels">stable</span>
                  )}
                  {at === 0 && <span className="badge">installed</span>}
                  {at > 0 && <span className="badge muted">not installed yet</span>}
                  <span className="muted small">{formatDate(r.published)}</span>
                  <button
                    className="link small"
                    style={{ marginLeft: "auto" }}
                    onClick={() => void openUrl(`${PROJECT_REPO_URL}/releases/tag/v${r.version}`)}
                  >
                    GitHub ↗
                  </button>
                  {at > 0 && manual && r.installable && (
                    <button
                      className="btn small primary"
                      disabled={pending}
                      title="Installs this version, backs up the database, and restarts"
                      onClick={() => {
                        install.mutate(r.version);
                        onClose();
                      }}
                    >
                      Install v{r.version}
                    </button>
                  )}
                </div>
                <div className="changelog-title">{title || "No notes"}</div>
                {rest.join("\n").trim() && <div className="changelog-notes small">{rest.join("\n").trim()}</div>}
              </div>
            );
          })}
          {q.hasNextPage && (
            <button className="btn small" disabled={q.isFetchingNextPage} onClick={() => void q.fetchNextPage()}>
              {q.isFetchingNextPage ? "Loading…" : "Older releases"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
