import { useId, useRef, useState } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { api, type BooruKey } from "../lib/api";
import { booruGapKey } from "../lib/booruGaps";

// These sites document inclusive numeric ID ranges. Other providers can be
// inspected locally without assuming they interpret the same search syntax.
const MAX_QUEUE_IDS = 10_000;
const rangeSearchSites = new Set(["danbooru", "safebooru", "e621", "e926"]);

/** The gap scan reads the local database. Navigating to Search asks the site. */
export function BooruGapRanges({ label }: { label: (site: BooruKey) => string }) {
  const qc = useQueryClient();
  const dialog = useRef<HTMLDialogElement>(null);
  const id = useId();
  const [open, setOpen] = useState(false);
  const [site, setSite] = useState("");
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
  const sites = status.data?.gapSites ?? [];
  const selected = sites.includes(site) ? site : sites[0];
  const canQueue = (status.data?.auditSites ?? []).includes(selected);
  const queued = status.data?.audits?.filter((a) => a.booru === selected) ?? [];
  const gaps = useInfiniteQuery({
    queryKey: booruGapKey(selected),
    queryFn: ({ pageParam }) => api.booruCachedGapRanges(selected, pageParam),
    enabled: open && !!selected,
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.nextAfterId ?? undefined,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    retry: false,
  });
  const rows = gaps.data?.pages.flatMap((p) => p.ranges) ?? [];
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
        onClose={() => setOpen(false)}
      >
        <header className="dialog-head">
          <h2 id={id}>Booru cache gaps</h2>
          <form method="dialog"><button className="btn small">Close</button></form>
        </header>
        <p id={`${id}-help`} className="small muted">
          These ID ranges aren't cached between the lowest and highest IDs observed for the site. Some IDs may belong to
          deleted, hidden, or skipped posts. Reviewing or queueing does not contact the site right away. Search results update
          these ranges; refresh to include changes from background jobs.
        </p>
        {status.isError ? (
          <p className="small err" role="alert">
            Couldn't load Booru sites. <button type="button" className="link" onClick={() => status.refetch()}>Try again</button>
          </p>
        ) : status.isPending ? (
          <p className="small muted" role="status">Checking which sites use numeric IDs…</p>
        ) : !selected ? (
          <p className="small muted">No sites with supported numeric post IDs.</p>
        ) : (
          <>
            <label className="booru-gap-site" htmlFor={`${id}-site`}>Booru</label>
            <select id={`${id}-site`} value={selected} onChange={(e) => setSite(e.target.value)}>
              {sites.map((key) => <option key={key} value={key}>{label(key)}</option>)}
            </select>
            <button type="button" className="btn small" disabled={gaps.isFetching}
              onClick={() => void qc.resetQueries({ queryKey: booruGapKey(selected), exact: true })}>
              Refresh gaps
            </button>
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
                <table className="table small booru-gap-table">
                  <thead>
                    <tr><th scope="col">Not cached</th><th scope="col">Background check</th><th scope="col">Search this site</th></tr>
                  </thead>
                  <tbody>
                    {rows.map((r) => {
                      const single = r.startId === r.endId;
                      const range = single ? `post:${r.startId}` : `post:${r.startId}-${r.endId}`;
                      const query = single ? `id:${r.startId}` : `id:${r.startId}..${r.endId}`;
                      const lowId = Number(r.startId);
                      const highId = Number(r.endId);
                      const valid = /^\d+$/.test(r.startId) && /^\d+$/.test(r.endId) &&
                        Number.isSafeInteger(lowId) && Number.isSafeInteger(highId) &&
                        lowId > 0 && highId >= lowId;
                      const isQueued = valid && queued.some((a) => a.lowId <= lowId && a.highId >= highId);
                      const waiting = queue.isPending && queue.variables?.booru === selected &&
                        queue.variables.lowId === lowId && queue.variables.highId === highId;
                      return (
                        <tr key={range}>
                          <td><code>{range}</code></td>
                          <td>
                            {isQueued ? <span className="ok">Queued</span> : !canQueue ? (
                              <span className="muted">Not available</span>
                            ) : !valid ? (
                              <span className="muted">ID outside queue range</span>
                            ) : highId - lowId >= MAX_QUEUE_IDS ? (
                              <span className="muted" title="Use Check older ID range to enter a smaller range.">Queue up to 10,000 IDs at a time</span>
                            ) : (
                              <button type="button" className="btn small"
                                aria-label={`Add ${range} to queue for ${label(selected)}`}
                                disabled={queue.isPending}
                                onClick={() => queue.mutate({ booru: selected, lowId, highId })}>
                                {waiting ? "Adding…" : "Add to queue"}
                              </button>
                            )}
                          </td>
                          <td>
                            {rangeSearchSites.has(selected) ? (
                              <Link className="btn small"
                                aria-label={`Search ${label(selected)} for ${range}`}
                                to={`/boorus?${new URLSearchParams({ q: query, booru: selected })}`}
                                state={{ back: true }}
                              >
                                Search
                              </Link>
                            ) : <span className="muted">Range search unavailable</span>}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
                {canQueue ? (
                  <p className="small muted">New ranges go to the front of this site's background checks. Requests still use the regular crawl pace.</p>
                ) : (
                  <p className="small muted">Queueing requires a supported site selected for background cache fill.</p>
                )}
                {queue.variables?.booru === selected && queue.isError && <p className="small err" role="alert">{String(queue.error)}</p>}
                {queue.variables?.booru === selected && queue.isSuccess && <p className="small ok" role="status">Added the range to the background queue.</p>}
                {gaps.isFetchNextPageError && <p className="small err" role="alert">{String(gaps.error)}</p>}
                {gaps.hasNextPage && (
                  <button type="button" className="btn small booru-gap-more" disabled={gaps.isFetching}
                    onClick={() => void gaps.fetchNextPage()}>
                    {gaps.isFetchingNextPage ? "Loading…" : gaps.isFetchNextPageError ? "Retry loading more" : "Load more ranges"}
                  </button>
                )}
              </>
            )}
          </>
        )}
      </dialog>
    </>
  );
}
