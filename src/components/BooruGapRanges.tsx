import { useId, useLayoutEffect, useRef, useState, type MouseEvent } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useLocation, useNavigationType } from "react-router-dom";
import { api, type BooruKey, type BooruGapQueueRange } from "../lib/api";
import { booruGapKey } from "../lib/booruGaps";
import { ask, save } from "@tauri-apps/plugin-dialog";
import { copyText } from "../lib/clipboard";
import { BooruScanWindows } from "./BooruScanWindows";

const scanSites = ["sankaku", "idolcomplex"];

const MAX_QUEUE_BATCH = 500;

function numericRange(startId: string, endId: string): BooruGapQueueRange | undefined {
  const lowId = Number(startId);
  const highId = Number(endId);
  if (!/^\d+$/.test(startId) || !/^\d+$/.test(endId) || !Number.isSafeInteger(lowId) ||
      !Number.isSafeInteger(highId) || highId >= Number.MAX_SAFE_INTEGER || lowId <= 0 || highId < lowId) return;
  return { lowId, highId };
}
// Only offer Search where the provider supports the required ID filters.
const rangeSearchSites = new Set(["danbooru", "safebooru", "e621", "e926", "bleachbooru", "atfbooru", "yandere", "konachan", "sakugabooru", "rule34us", "gelbooru"]);
const singleIdSearchSites = new Set(["rule34xxx", "safebooruorg", "tbib", "xbooru", "rule34hentai"]);

// Route changes unmount Settings. Restore only the history entry that the
// user left through a gap search, not a fresh visit to Settings.
let gapSearchReturn: { key: string; site: string; scroll: number } | undefined;

// Backdrop events target the dialog, as do clicks on its own padding.
function isBackdrop(e: MouseEvent<HTMLDialogElement>) {
  if (e.target !== e.currentTarget) return false;
  const { left, right, top, bottom } = e.currentTarget.getBoundingClientRect();
  return e.clientX < left || e.clientX > right || e.clientY < top || e.clientY > bottom;
}

/** The gap scan reads the local database. Navigating to Search asks the site. */
export function BooruGapRanges({ label }: { label: (site: BooruKey) => string }) {
  const qc = useQueryClient();
  const { key: locationKey } = useLocation();
  const navigation = useNavigationType();
  const dialog = useRef<HTMLDialogElement>(null);
  const pressedBackdrop = useRef(false);
  const pendingScroll = useRef<{ site: string; scroll: number } | undefined>(undefined);
  const id = useId();
  const [open, setOpen] = useState(false);
  const [site, setSite] = useState("");
  const [exportFormat, setExportFormat] = useState<"ids" | "urls">("ids");
  const gapExport = useMutation({
    mutationFn: async ({ booru, count, urls, toFile }: { booru: string; count: string; urls: boolean; toFile: boolean }) => {
      const path = toFile ? await save({
        defaultPath: `${booru}-cache-gaps.txt`, filters: [{ name: "Text", extensions: ["txt"] }],
      }) : null;
      if (toFile && !path) return undefined;
      const text = await api.exportBooruGaps(booru, urls, count, path);
      if (text != null) {
        await copyText(text).catch(() => { throw new Error("Could not copy the gap list. Try Save as .txt."); });
      }
      return toFile ? "Saved the gap list." : "Copied the gap list.";
    },
  });
  const status = useQuery({
    queryKey: ["booruFill"],
    queryFn: api.booruFillStatus,
    enabled: open,
    refetchInterval: open ? 10_000 : false,
  });
  const queue = useMutation({
    mutationFn: api.queueBooruGapCheck,
    onSuccess: () => qc.invalidateQueries({ queryKey: ["booruFill"] }),
    onError: () => qc.invalidateQueries({ queryKey: ["booruFill"] }),
  });
  const queueBatch = useMutation({
    mutationFn: async ({ booru, ranges }: { booru: string; ranges: BooruGapQueueRange[] }) => {
      const total = { added: 0, alreadyQueued: 0, invalid: 0, queueFull: 0 };
      // The latest submission runs first; submit batches from the end to
      // preserve the loaded list's order while keeping IPC requests bounded.
      for (let end = ranges.length; end > 0; end -= MAX_QUEUE_BATCH) {
        const result = await api.queueBooruGapChecks({ booru, ranges: ranges.slice(Math.max(0, end - MAX_QUEUE_BATCH), end) });
        total.added += result.added;
        total.alreadyQueued += result.alreadyQueued;
        total.invalid += result.invalid;
        total.queueFull += result.queueFull;
      }
      return total;
    },
    onSuccess: () => qc.invalidateQueries({ queryKey: ["booruFill"] }),
    onError: () => qc.invalidateQueries({ queryKey: ["booruFill"] }),
  });
  const clearQueue = useMutation({
    mutationFn: api.clearBooruGapQueue,
    onSettled: () => qc.invalidateQueries({ queryKey: ["booruFill"] }),
  });
  const queuePending = queue.isPending || queueBatch.isPending || clearQueue.isPending;
  const sites = status.data ? [...(status.data.gapSites ?? []), ...scanSites] : [];
  const selected = sites.includes(site) ? site : sites[0];
  const scans = scanSites.includes(selected);
  const canQueue = (status.data?.auditSites ?? []).includes(selected);
  const queued = status.data?.audits?.filter((a) => a.booru === selected) ?? [];
  const covered = ({ lowId, highId }: BooruGapQueueRange) => queued.some((a) => a.lowId <= lowId && a.highId >= highId);
  const gaps = useInfiniteQuery({
    queryKey: booruGapKey(selected),
    queryFn: ({ pageParam }) => api.booruCachedGapRanges(selected, pageParam),
    enabled: open && !!selected && !scans,
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.nextAfterId ?? undefined,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    retry: false,
  });
  useLayoutEffect(() => {
    if (navigation !== "POP" || gapSearchReturn?.key !== locationKey || !dialog.current) return;
    const { site, scroll } = gapSearchReturn;
    gapSearchReturn = undefined;
    pendingScroll.current = { site, scroll };
    setSite(site);
    setOpen(true);
    if (!dialog.current.open) dialog.current.showModal();
  }, [locationKey, navigation]);

  useLayoutEffect(() => {
    const restore = pendingScroll.current;
    if (!open || !restore || !status.data || !dialog.current) return;
    if (!sites.includes(restore.site)) {
      pendingScroll.current = undefined;
    } else if (selected === restore.site && (scans || gaps.data)) {
      dialog.current.scrollTop = restore.scroll;
      pendingScroll.current = undefined;
    }
  }, [gaps.data, open, selected, sites, status.data, scans]);

  const count = gaps.data?.pages[0]?.missingCount;
  const coverage = gaps.data?.pages[0]?.coverage ?? [];
  const totalCached = coverage.reduce((sum, span) => sum + BigInt(span.cachedCount), 0n);
  const totalMissing = BigInt(count ?? "0");
  const ratio = (cached: bigint, missing: bigint) =>
    cached + missing === 0n ? 0 : Number(cached * 10000n / (cached + missing)) / 100;
  const coverageBar = (cached: bigint, missing: bigint) => {
    const percent = ratio(cached, missing);
    return <div className="row gap" style={{ minWidth: 110 }}>
      <progress aria-label={`${percent}% of IDs cached`} value={percent} max={100} style={{ width: 90, accentColor: "var(--accent)" }} />
      <span className="muted">{percent.toLocaleString()}%</span>
    </div>;
  };
  const rows = gaps.data?.pages.flatMap((p) => p.ranges) ?? [];
  const eligible = rows.flatMap((r) => {
    const ids = numericRange(r.startId, r.endId);
    return ids && !covered(ids) ? [ids] : [];
  });
  const batchSize = eligible.length;
  return (
    <>
      <button type="button" className="btn small" aria-haspopup="dialog" onClick={() => {
        dialog.current?.showModal();
        setOpen(true);
      }}>Review cache gaps…</button>
      <dialog
        className="booru-gap-dialog"
        ref={dialog}
        aria-labelledby={id}
        aria-describedby={`${id}-help`}
        onPointerDown={(e) => { pressedBackdrop.current = isBackdrop(e); }}
        onClick={(e) => {
          if (pressedBackdrop.current && isBackdrop(e)) e.currentTarget.close();
          pressedBackdrop.current = false;
        }}
        onClose={() => {
          pressedBackdrop.current = false;
          pendingScroll.current = undefined;
          setOpen(false);
        }}
      >
        <header className="dialog-head">
          <h2 id={id}>Booru cache gaps</h2>
          <form method="dialog"><button className="btn small">Close</button></form>
        </header>
        <p id={`${id}-help`} className="small muted">
          {scans ? "Review completed and partial scans. Queued scans and manual Browse searches use the normal request pace." :
            "These ID ranges aren’t cached between the lowest and highest IDs observed for the site. Some IDs may belong to deleted, hidden, or skipped posts. Search results update these ranges; refresh to include background changes."}
        </p>
        {status.isError ? (
          <p className="small err" role="alert">
            Couldn't load Booru sites. <button type="button" className="link" onClick={() => status.refetch()}>Try again</button>
          </p>
        ) : status.isPending ? (
          <p className="small muted" role="status">Loading Booru cache review…</p>
        ) : !selected ? (
          <p className="small muted">No sites available for cache review.</p>
        ) : (
          <>
            <label className="booru-gap-site" htmlFor={`${id}-site`}>Booru</label>
            <select id={`${id}-site`} value={selected} onChange={(e) => setSite(e.target.value)}>
              {sites.map((key) => <option key={key} value={key}>{label(key)}</option>)}
            </select>
            {scans ? (open && <BooruScanWindows key={selected} booru={selected} onBrowse={(e) => {
              if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.altKey || e.ctrlKey || e.shiftKey) return;
              gapSearchReturn = { key: locationKey, site: selected, scroll: dialog.current?.scrollTop ?? 0 };
            }} />) : <>
            <button type="button" className="btn small" disabled={gaps.isFetching}
              onClick={() => void qc.resetQueries({ queryKey: booruGapKey(selected), exact: true })}>
              Refresh gaps
            </button>{" "}
            {queued.length > 0 && <button type="button" className="btn small" disabled={queuePending}
              onClick={async () => {
                if (await ask(`Clear ${queued.length.toLocaleString()} queued checks on ${label(selected)}? Cached posts and other sites are kept.`)) clearQueue.mutate(selected);
              }}>Clear queue ({queued.length.toLocaleString()})</button>}
            {clearQueue.variables === selected && clearQueue.isError && <p className="small err" role="alert">{String(clearQueue.error)}</p>}
            {clearQueue.variables === selected && clearQueue.isSuccess && <p className="small ok" role="status">Cleared {clearQueue.data.toLocaleString()} queued checks.</p>}
            {coverage.length > 0 && <details className="small">
              <summary>Cache coverage · {ratio(totalCached, totalMissing).toLocaleString()}% of observed ID span cached</summary>
              <p className="muted">Counts cover the lowest to highest numeric IDs observed in this cache, not the site's entire library. Missing IDs may be deleted, hidden or unassigned.</p>
              <table className="table small">
                <thead><tr><th>Post ID span</th><th>Cached</th><th>Missing IDs</th><th>Coverage</th></tr></thead>
                <tbody>
                  <tr><th>Everything ({BigInt(coverage[0].startId).toLocaleString()}–{BigInt(coverage.at(-1)!.endId).toLocaleString()})</th>
                    <td>{totalCached.toLocaleString()}</td><td>{totalMissing.toLocaleString()}</td><td>{coverageBar(totalCached, totalMissing)}</td></tr>
                  {coverage.map((span) => <tr key={span.startId}>
                    <td>{BigInt(span.startId).toLocaleString()}–{BigInt(span.endId).toLocaleString()}</td>
                    <td>{BigInt(span.cachedCount).toLocaleString()}</td>
                    <td>{BigInt(span.missingCount).toLocaleString()}</td>
                    <td>{coverageBar(BigInt(span.cachedCount), BigInt(span.missingCount))}</td>
                  </tr>)}
                </tbody>
              </table>
            </details>}
            {gaps.isPending ? (
              <p className="small muted" role="status">Checking the local cache…</p>
            ) : gaps.isError && !gaps.data ? (
              <p className="small err" role="alert">
                {String(gaps.error)} <button type="button" className="link" onClick={() => gaps.refetch()}>Try again</button>
              </p>
            ) : rows.length === 0 && !gaps.hasNextPage ? (
              <p className="small muted" role="status">No gaps found between cached IDs on {label(selected)}.</p>
            ) : (
              <>
                {count != null && count !== "0" && (
                  <div className="small">
                    <p><b>Export gaps:</b> {BigInt(count).toLocaleString()} IDs on {label(selected)} across all pages.</p>
                    <label>Format <select value={exportFormat} onChange={(e) => setExportFormat(e.target.value === "urls" ? "urls" : "ids")}>
                      <option value="ids">Post IDs (JSON)</option>
                      <option value="urls">Full post URLs</option>
                    </select></label>{" "}
                    <button type="button" className="btn small" disabled={gaps.isFetching || gapExport.isPending}
                      onClick={() => gapExport.mutate({ booru: selected, count, urls: exportFormat === "urls", toFile: false })}>
                      Copy to clipboard
                    </button>{" "}
                    <button type="button" className="btn small" disabled={gaps.isFetching || gapExport.isPending}
                      onClick={() => gapExport.mutate({ booru: selected, count, urls: exportFormat === "urls", toFile: true })}>
                      Save as .txt
                    </button>
                    {gapExport.variables?.booru === selected && gapExport.isError && <p className="err" role="alert">{String(gapExport.error)}</p>}
                    {gapExport.variables?.booru === selected && gapExport.data && <p role="status">{gapExport.data}</p>}
                  </div>
                )}
                {canQueue && (
                  <p className="small">
                    <button type="button" className="btn small" disabled={!batchSize || queuePending}
                      onClick={() => queueBatch.mutate({ booru: selected, ranges: eligible })}>
                      {queueBatch.isPending ? "Adding…" : "Queue loaded gaps"}
                    </button>{" "}
                    <span className="muted">
                      {!batchSize ? "No eligible unqueued ranges in this list." :
                        `${batchSize.toLocaleString()} eligible loaded ranges ready to queue.`}
                    </span>
                  </p>
                )}
                <table className="table small booru-gap-table">
                  <thead>
                    <tr><th scope="col">Not cached</th><th scope="col">Background check</th><th scope="col">Completed / empty</th><th scope="col">Search this site</th></tr>
                  </thead>
                  <tbody>
                    {rows.map((r) => {
                      const single = r.startId === r.endId;
                      const range = single ? `post:${r.startId}` : `post:${r.startId}-${r.endId}`;
                      // Shimmie accepts an exclusive upper bound; include the last missing ID.
                      const below = !single && selected === "rule34hentai" && /^\d+$/.test(r.endId)
                        ? (BigInt(r.endId) + 1n).toString() : null;
                      // Gelbooru and Rule34.us use two exclusive bounds; keep both gap endpoints.
                      const query = below ? `id:<${below}` : single ? `id:${r.startId}` :
                        (selected === "rule34us" || selected === "gelbooru") ? `id:<${BigInt(r.endId) + 1n} id:${BigInt(r.startId) - 1n}>` :
                        `id:${r.startId}..${r.endId}`;
                      const ids = numericRange(r.startId, r.endId);
                      const { lowId, highId } = ids ?? { lowId: 0, highId: 0 };
                      const isQueued = ids && covered(ids);
                      const waiting = queue.isPending && queue.variables?.booru === selected &&
                        queue.variables.lowId === lowId && queue.variables.highId === highId;
                      return (
                        <tr key={range}>
                          <td><code>{range}</code></td>
                          <td>
                            {isQueued ? <span className="ok">Queued</span> : !canQueue ? (
                              <span className="muted">Not available</span>
                            ) : !ids ? (
                              <span className="muted">ID outside queue range</span>
                            ) : (
                              <button type="button" className="btn small"
                                aria-label={`Add ${range} to queue for ${label(selected)}`}
                                disabled={queuePending}
                                onClick={() => queue.mutate({ booru: selected, lowId, highId })}>
                                {waiting ? "Adding…" : "Add to queue"}
                              </button>
                            )}
                          </td>
                          <td title={r.lastChecked ? `Last completed ${new Date(r.lastChecked * 1000).toLocaleString()}` : "No completed checks recorded yet"}>
                            {r.checks.toLocaleString()} / {r.emptyChecks.toLocaleString()}
                          </td>
                          <td>
                            {below || rangeSearchSites.has(selected) || (single && singleIdSearchSites.has(selected)) ? (
                              <Link className="btn small"
                                aria-label={below ? `Find uncached posts below ${below} on ${label(selected)}` : `Find uncached ${range} on ${label(selected)}`}
                                title={below ? "May include posts older than this gap." : undefined}
                                to={`/boorus?${new URLSearchParams({ q: `cache:no ${query}`, booru: selected })}`}
                                state={{ back: true }}
                                onClick={(e) => {
                                  if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.altKey || e.ctrlKey || e.shiftKey) return;
                                  gapSearchReturn = { key: locationKey, site: selected, scroll: dialog.current?.scrollTop ?? 0 };
                                }}
                              >
                                {below ? "Find uncached below" : "Find uncached"}
                              </Link>
                            ) : <span className="muted">Range search unavailable</span>}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
                {canQueue ? (
                  <p className="small muted">New ranges go to the front of the background queue at the usual pace. Completed / empty counts record successful whole background checks (and exact-ID lookups) covering this gap from this version onward; errors and interrupted scans do not count. Refresh gaps to update the counts.</p>
                ) : (
                  <p className="small muted">Queueing requires a supported site selected for background cache fill.</p>
                )}
                {queue.variables?.booru === selected && queue.isError && <p className="small err" role="alert">{String(queue.error)}</p>}
                {queue.variables?.booru === selected && queue.isSuccess && <p className="small ok" role="status">Added the range to the background queue.</p>}
                {queueBatch.variables?.booru === selected && queueBatch.isError && (
                  <p className="small err" role="alert">{String(queueBatch.error)}</p>
                )}
                {queueBatch.variables?.booru === selected && queueBatch.data && (
                  <p className="small" role="status">
                    Added {queueBatch.data.added} to the background queue.
                    {queueBatch.data.queueFull > 0 && ` Queue full: ${queueBatch.data.queueFull} not added.`}
                    {queueBatch.data.alreadyQueued > 0 && ` Already covered: ${queueBatch.data.alreadyQueued}.`}
                    {queueBatch.data.invalid > 0 && ` Ineligible: ${queueBatch.data.invalid}.`}
                  </p>
                )}
                {gaps.isFetchNextPageError && <p className="small err" role="alert">{String(gaps.error)}</p>}
                {gaps.hasNextPage && (
                  <button type="button" className="btn small booru-gap-more" disabled={gaps.isFetching}
                    onClick={() => void gaps.fetchNextPage()}>
                    {gaps.isFetchingNextPage ? "Loading…" : gaps.isFetchNextPageError ? "Retry loading more" : "Load more ranges"}
                  </button>
                )}
              </>
            )}
            </>}
          </>
        )}
      </dialog>
    </>
  );
}
