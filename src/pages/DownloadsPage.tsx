import { appCreatorPath, appPostPath } from "../lib/nav";
import { NetworkPauseNotice } from "../components/NetworkPause";
import { useEffect, useRef, useState } from "react";
import { SpeedGraph } from "../components/SpeedGraph";
import { formatRate, useStatusSnapshot } from "../lib/status";
import { ask } from "../lib/ask";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useVirtualizer } from "@tanstack/react-virtual";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, type DownloadRow, type DownloadStatus, type Progress, type SiteId } from "../lib/api";
import { SITE_LABELS, booruPostOf, postPath, siteUrl } from "../lib/site";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatDateTime, kindFromName, localSrc } from "../lib/media";
import { MediaViewer, type ViewerItem } from "../components/MediaViewer";
import { SourceIcon } from "../components/SourceIcon";
import { notify } from "../components/Toasts";

const EMPTY_HISTORY: number[] = [];

const TABS: { id: DownloadStatus | undefined; label: string }[] = [
  { id: undefined, label: "All" },
  // Running downloads first, then what's waiting in the queue.
  { id: "active", label: "Active" },
  { id: "paused", label: "Paused" },
  { id: "failed", label: "Failed" },
  { id: "done", label: "Done" },
];

/** "Active" shows the running downloads followed by the queued ones. */
async function listFor(tab: DownloadStatus | undefined): Promise<DownloadRow[]> {
  if (tab !== "active") return api.downloads(tab, 2000);
  const [running, queued] = await Promise.all([api.downloads("active", 2000), api.downloads("queued", 2000)]);
  return [...running, ...queued];
}

/** "14:05" today, else with the date. */
function untilText(unix: number): string {
  const d = new Date(unix * 1000);
  const mins = Math.max(1, Math.round((unix * 1000 - Date.now()) / 60000));
  const left = mins < 60 ? `${mins} min` : `${Math.floor(mins / 60)} h ${mins % 60} min`;
  const time = d.toDateString() === new Date().toDateString() ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : formatDateTime(unix);
  return `${time} (in ${left})`;
}

export function DownloadsPage() {
  const qc = useQueryClient();
  const [tab, setTab] = useState<DownloadStatus | undefined>(undefined);
  const [progress, setProgress] = useState<Record<number, Progress>>({});
  const [viewing, setViewing] = useState<number | null>(null);
  const [siteMenuOpen, setSiteMenuOpen] = useState(false);
  const sourceSummary = useRef<HTMLElement>(null);
  const sourceMenu = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const menu = sourceMenu.current;
    if (!siteMenuOpen || !menu) return;
    const dismiss = (e: PointerEvent) => {
      if (e.target instanceof Node && !menu.contains(e.target)) menu.open = false;
    };
    document.addEventListener("pointerdown", dismiss, true);
    return () => document.removeEventListener("pointerdown", dismiss, true);
  }, [siteMenuOpen]);
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const queueSources = useQuery({
    queryKey: ["downloadQueueSources"],
    queryFn: api.downloadQueueSources,
    enabled: siteMenuOpen,
    refetchInterval: siteMenuOpen ? 4000 : false,
  });
  const holding = useQuery({ queryKey: ["updateHolding"], queryFn: api.updateHoldingQueue, refetchInterval: 2000 });
  const summary = useQuery({ queryKey: ["dlSummary"], queryFn: api.downloadSummary, refetchInterval: 3000 });
  const holds = useQuery({ queryKey: ["downloadHolds"], queryFn: api.downloadHolds, refetchInterval: 5000 });
  useTauriEvent("download-holds", () => qc.invalidateQueries({ queryKey: ["downloadHolds"] }));
  const lift = (source: string | null) =>
    api.releaseDownloadHold(source).then(() => {
      qc.invalidateQueries({ queryKey: ["downloadHolds"] });
      refresh();
    });
  const rows = useQuery({ queryKey: ["downloads", tab], queryFn: () => listFor(tab), refetchInterval: 4000 });

  useTauriEvent<Progress>("download-progress", (p) => setProgress((m) => ({ ...m, [p.id]: p })));
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["downloads"] });
    qc.invalidateQueries({ queryKey: ["dlSummary"] });
    qc.invalidateQueries({ queryKey: ["downloadQueueSources"] });
  };
  useTauriEvent("download-status", refresh);
  useTauriEvent("downloads-changed", refresh);

  const act = useMutation({ mutationFn: (f: () => Promise<unknown>) => f(), onSettled: refresh });
  const paused = settings.data?.paused;
  const togglePause = useMutation({
    mutationFn: () => api.setPaused(!paused),
    onSuccess: (s) => qc.setQueryData(["settings"], s),
  });

  const toggleSource = useMutation({
    mutationFn: ({ key, paused }: { key: string; paused: boolean }) => api.setDownloadSourcePaused(key, !paused),
    onSettled: refresh,
    onError: (e) => notify(`Couldn't change the site's queue: ${e}`, "err"),
  });
  const list = rows.data ?? [];
  const parent = useRef<HTMLDivElement>(null);
  const virt = useVirtualizer({ count: list.length, getScrollElement: () => parent.current, estimateSize: () => 58, overscan: 12 });
  const speed = Object.values(progress)
    .filter((p) => list.some((r) => r.id === p.id && r.status === "active"))
    .reduce((a, p) => a + p.speed, 0);
  const s = summary.data;
  const activeCount = s && s.active + s.queued;
  const allCount = s && s.active + s.queued + s.paused + s.failed + s.done;
  const net = useStatusSnapshot().data?.net;
  const bits = settings.data?.statusBits ?? false;
  // Everything finished in the current list can be played, with prev/next.
  const playable: ViewerItem[] = list
    .filter((r) => r.status === "done" && r.libraryId != null && kindFromName(r.name) !== "other")
    .map((r) => ({ src: localSrc(r.libraryId!), name: r.name, kind: kindFromName(r.name), localId: r.libraryId!, dest: r.dest, quality: r.quality }));
  const play = (id: number) => {
    const i = playable.findIndex((p) => p.localId === id);
    if (i >= 0) setViewing(i);
  };

  return (
    <div className="page downloads-page">
      <NetworkPauseNotice />
      <header className="page-head">
        <div className="dl-hero">
          <div className="dl-hero-top">
            <SpeedGraph history={net?.history ?? EMPTY_HISTORY} className="dl-hero-graph" />
            <h1>Downloads</h1>
            <div className="dl-hero-stats">
              <div>
                <span>Current</span>
                <b>{formatRate(net?.rate ?? speed, bits)}</b>
              </div>
              <div>
                <span>Peak</span>
                <b>{formatRate(net?.peak ?? 0, bits)}</b>
              </div>
              <div title="Read from the network this session: downloads, media, thumbnails and site pages">
                <span>This session</span>
                <b>{formatBytes(net?.total ?? 0)}</b>
              </div>
            </div>
          </div>
          <div className="row gap wrap dl-hero-bar">
            <button className={`btn ${paused ? "primary" : ""}`} onClick={() => togglePause.mutate()}>
              {paused ? "▶ Resume all" : "❚❚ Pause all"}
            </button>
            <details
              ref={sourceMenu}
              className="popover-anchor dl-source-dropdown"
              onToggle={(e) => setSiteMenuOpen(e.currentTarget.open)}
              onKeyDown={(e) => {
                if (e.key === "Escape" && e.currentTarget.open) {
                  e.currentTarget.open = false;
                  sourceSummary.current?.focus();
                }
              }}
            >
              <summary className="btn" ref={sourceSummary}>Pause by site ▾</summary>
              <div className="popover dl-source-popover">
                <p className="small muted">
                  Pausing a site stops new downloads there for this session. Running downloads finish.
                </p>
                {queueSources.isPending ? <p>Loading sites…</p> :
                  queueSources.isError ? <p className="err">Couldn’t load the queue’s sites.</p> :
                  !queueSources.data?.length ? <p className="muted">No sites with queued work.</p> :
                  queueSources.data.map((source) => (
                    <button
                      key={source.key}
                      className={`btn row gap ${source.paused ? "primary" : ""}`}
                      disabled={toggleSource.isPending}
                      onClick={() => toggleSource.mutate(source)}
                      aria-label={`${source.paused ? "Resume" : "Pause"} ${source.label} downloads`}
                    >
                      <span aria-hidden="true">{source.paused ? "▶" : "❚❚"}</span>
                      {source.label}
                      {source.paused && <span className="small">· Paused</span>}
                    </button>
                  ))}
              </div>
            </details>
            <button className="btn" onClick={() => act.mutate(api.retryFailed)} disabled={!s?.failed}>
              Retry failed
            </button>
            <button className="btn ghost" onClick={() => act.mutate(() => api.clearDownloads("finished"))} disabled={!s?.done}>
              Clear finished
            </button>
            <button className="btn ghost" onClick={() => act.mutate(() => api.clearDownloads("failed"))} disabled={!s?.failed}>
              Clear failed
            </button>
            <button
              className="btn ghost danger"
              disabled={!allCount}
              onClick={async () =>
                await ask(
                  "Clear the whole download list?\n\nDownloads in progress or waiting are cancelled and their partial files deleted. " +
                    "Files that already finished stay on disk.\n\nPosts from followed creators that were cancelled this way won't be queued again by the automatic check; use “Download all” on the creator to get them back.",
                ) && act.mutate(() => api.clearDownloads("all"))
              }
            >
              Clear all…
            </button>
            {s && (
              <span className="muted small">
                {s.active} active · {s.queued} queued · {s.failed} failed · {s.done} done ({formatBytes(s.bytesDone)})
                {!!settings.data?.speedLimit && (
                  <span title="Download speed limit (Settings)">
                    {" "}
                    · limited to {settings.data.speedLimit} {settings.data.speedLimitUnit}
                  </span>
                )}
              </span>
            )}
          </div>
        </div>
        {holds.data?.disk && (
          <div className="hold-banner">
            <span>
              <b>The download drive is full.</b> Downloads wait until there's{" "}
              {formatBytes(holds.data.disk.need)} free
              {holds.data.disk.free != null && <> (now {formatBytes(holds.data.disk.free)})</>} and start again by
              themselves.
            </span>
            <button className="btn small" onClick={() => lift(null)} title="Start the downloads now">
              Try now
            </button>
          </div>
        )}
        {holds.data?.sources.map((h) => (
          <div key={h.source} className="hold-banner">
            <span>
              <b>{h.label}</b>: {h.reason}. Its downloads wait until {untilText(h.until)} and then start again by
              themselves.
            </span>
            <button className="btn small" onClick={() => lift(h.source)} title="Start this host's downloads now">
              Try now
            </button>
          </div>
        ))}
        {holding.data && (
          <div className="notice">
            An update is waiting for running downloads and booru cache work. New downloads are on hold.
            See the sidebar to manage the update.
          </div>
        )}
        <div className="tabs">
          {TABS.map(({ id, label }) => {
            const count = id === undefined ? allCount : id === "active" ? activeCount : s?.[id];
            return (
              <button key={label} className={tab === id ? "active" : ""} onClick={() => setTab(id)}>
                {count === undefined ? label : `${label} (${count.toLocaleString()})`}
              </button>
            );
          })}
        </div>
      </header>
      {list.length === 0 && <div className="empty">Nothing here.</div>}
      <div ref={parent} className="dl-scroll">
        <div style={{ height: virt.getTotalSize(), position: "relative" }}>
          {virt.getVirtualItems().map((v) => {
            const r = list[v.index];
            return (
              <div key={r.id} className="dl-row" style={{ transform: `translateY(${v.start}px)`, height: v.size }}>
                <Row r={r} p={progress[r.id]} act={(f) => act.mutate(f)} play={play} />
              </div>
            );
          })}
        </div>
      </div>
      {viewing != null && (
        <MediaViewer
          items={playable}
          index={viewing}
          onIndex={setViewing}
          onClose={() => setViewing(null)}
          onDeleted={() => {
            setViewing(null);
            refresh();
          }}
        />
      )}
    </div>
  );
}

/** The download's post on its booru or site, in the default web browser. */
async function openPostInBrowser(r: DownloadRow) {
  try {
    const bp = booruPostOf(r.postId);
    const url = bp
      ? await api.booruPostUrl(bp.key, bp.id)
      : siteUrl((await api.sites()).find((s) => s.id === r.site), postPath(r.site, r.service, r.creatorId, r.postId));
    if (!url || !/^https?:\/\//.test(url)) throw new Error("no address for this post");
    await openUrl(url);
  } catch (e) {
    notify(`Couldn't open the post: ${e}`, "err");
  }
}

function Row({
  r,
  p,
  act,
  play,
}: {
  r: DownloadRow;
  p?: Progress;
  act: (f: () => Promise<unknown>) => void;
  play: (id: number) => void;
}) {
  const done = r.status === "active" && p ? p.doneBytes : r.doneBytes;
  const total = (r.status === "active" && p?.totalBytes) || r.totalBytes;
  const pct = r.status === "done" ? 100 : total ? Math.min(100, (done / total) * 100) : 0;
  return (
    <>
      <div className="dl-main">
        <div className="ellipsis" title={r.dest}>
          <span className={`status-dot ${r.status}`} /> <SourceIcon site={r.site} url={r.url} postId={r.postId} /> {r.name}
          {r.quality && (
            <span className="badge warn" title="The original couldn't be downloaded, so a lower-quality version is used">
              LQ {r.quality}
            </span>
          )}
          {r.via && (
            <span className="badge" title={`The same file from the same post on ${SITE_LABELS[r.via as SiteId] ?? r.via}, to spread the load over the sites`}>
              via {SITE_LABELS[r.via as SiteId] ?? r.via}
            </span>
          )}
        </div>
        <div className="muted small ellipsis">
          {r.service === "booru" ? (
            // Browsed on the boorus, not under a creator: the search.
            <Link to={`/boorus?q=${encodeURIComponent(r.creatorId)}`} title="Search the boorus for this again">
              {r.creatorName}
            </Link>
          ) : (
            <Link to={appCreatorPath(r.site, r.service, r.creatorId)} title="Open this creator's page">
              {r.creatorName}
            </Link>
          )}{" "}
          ·{" "}
          <Link
            to={
              r.service === "booru"
                ? `/boorus?q=${encodeURIComponent(r.creatorId)}&booru=${booruPostOf(r.postId)?.key ?? ""}`
                : booruPostOf(r.postId)
                ? `${appCreatorPath(r.site, r.service, r.creatorId)}?booru=${booruPostOf(r.postId)!.key}`
                : appPostPath(r.site, r.service, r.creatorId, r.postId)
            }
          >
            {r.postTitle ?? r.postId}
          </Link>
          {r.error && r.status !== "done" && r.status !== "active" && <span className="err"> · {r.error}</span>}
        </div>
        <div className="bar">
          <div className={`bar-fill ${r.status}`} style={{ width: `${pct}%` }} />
        </div>
      </div>
      <div className="dl-size muted small">
        {r.status === "active" && p ? `${formatBytes(p.speed)}/s · ` : ""}
        {formatBytes(done)} / {formatBytes(total)}
      </div>
      <div className="dl-actions">
        {(r.status === "queued" || r.status === "active") && (
          <button className="icon-btn" title="Pause" onClick={() => act(() => api.pauseDownload(r.id))}>
            ❚❚
          </button>
        )}
        {(r.status === "paused" || r.status === "failed") && (
          <button className="icon-btn" title="Resume" onClick={() => act(() => api.resumeDownload(r.id))}>
            ▶
          </button>
        )}
        {r.status === "done" && r.libraryId != null && kindFromName(r.name) !== "other" && (
          <button className="icon-btn" title="Play" onClick={() => play(r.libraryId!)}>
            ▶
          </button>
        )}
        <button className="icon-btn" title="Open the post in your web browser" onClick={() => void openPostInBrowser(r)}>
          🔗
        </button>
        {r.status === "done" && (
          <button className="icon-btn" title="Show in folder" onClick={() => revealItemInDir(r.dest)}>
            📂
          </button>
        )}
        {r.status === "done" && r.libraryId != null && (
          <button
            className="icon-btn danger-text"
            title="Delete from disk and never download it again"
            onClick={async () => {
              if (!(await ask(`Delete “${r.name}” from disk?\n\nIt won't be downloaded again by post or bulk downloads.`))) return;
              act(() => api.deleteLibraryFile(r.libraryId!).then(() => notify(`Deleted ${r.name}`)));
            }}
          >
            🗑
          </button>
        )}
        <button className="icon-btn" title="Remove from list" onClick={() => act(() => api.removeDownload(r.id))}>
          ×
        </button>
      </div>
    </>
  );
}
