import { useState, type MouseEvent } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { api } from "../lib/api";
import { ask } from "@tauri-apps/plugin-dialog";

type Window = Awaited<ReturnType<typeof api.booruScanStatus>>["windows"][number];
const DAY_MS = 86_400_000;
const IDS_PER_WINDOW = 500;
const MAX_BULK_WINDOWS = 500;

function windowStart(key: string, numeric: boolean): number | null {
  if (numeric) {
    const start = Number(key);
    return /^[1-9]\d*$/.test(key) && Number.isSafeInteger(start) && start <= Number.MAX_SAFE_INTEGER - IDS_PER_WINDOW
      && (start - 1) % IDS_PER_WINDOW === 0 ? start : null;
  }
  const day = Date.parse(`${key}T00:00:00Z`);
  return /^\d{4}-\d{2}-\d{2}$/.test(key) && Number.isFinite(day)
    && new Date(day).toISOString().slice(0, 10) === key ? day : null;
}

function groupWindows(windows: Window[], numeric: boolean): Window[][] {
  const adjacent = numeric ? IDS_PER_WINDOW : DAY_MS;
  const groups: Window[][] = [];
  let lastStart: number | null = null;
  const ordered = windows.map((window) => ({ window, start: windowStart(window.key, numeric) }))
    .sort((a, b) => (a.start ?? Infinity) - (b.start ?? Infinity));
  for (const { window, start } of ordered) {
    // A manual mark records review, not success or resolution of scan errors.
    const covered = (window.state === "scanned" && !window.problem)
      || (window.manualReviewed && (window.state === "unscanned" || window.state === "partial"));
    if (covered && start !== null && lastStart !== null && start === lastStart + adjacent) {
      groups.at(-1)!.push(window);
    } else {
      groups.push([window]);
    }
    lastStart = covered ? start : null;
  }
  return groups;
}

const MONTH_AND_YEAR = new Intl.DateTimeFormat(undefined, { month: "long", year: "numeric", timeZone: "UTC" });

function dateRangeLabel(start: string, end: string): string {
  if (start === end) return start;
  if (start.endsWith("-01")) {
    const date = new Date(`${start}T00:00:00Z`);
    const year = start.slice(0, 4);
    if (start === `${year}-01-01` && end === `${year}-12-31`) return year;
    const next = new Date(date);
    next.setUTCMonth(next.getUTCMonth() + 1);
    if (new Date(next.getTime() - DAY_MS).toISOString().slice(0, 10) === end) {
      return MONTH_AND_YEAR.format(date);
    }
  }
  return `${start} – ${end}`;
}

export function BooruScanWindows({ booru, onBrowse }: { booru: string; onBrowse: (event: MouseEvent<HTMLAnchorElement>) => void }) {
  const numeric = booru === "sankaku";
  const initialDay = new Date(Date.now() - DAY_MS - DAY_MS / 2).toISOString().slice(0, 10);
  const [key, setKey] = useState(numeric ? "1" : initialDay);
  const [opened, setOpened] = useState("");
  const [rangeMode, setRangeMode] = useState<"range" | "year">("range");
  const [firstKey, setFirstKey] = useState("");
  const [lastKey, setLastKey] = useState("");
  const [year, setYear] = useState("");
  const qc = useQueryClient();
  const queryKey = ["booruScanStatus", booru];
  const status = useQuery({ queryKey, queryFn: () => api.booruScanStatus(booru), refetchInterval: 5_000 });
  const yesterday = status.data?.latestCompletedDay ?? initialDay;
  const change = useMutation({
    mutationFn: ({ key, queued, rescan }: { key: string; queued: boolean; rescan?: boolean }) => api.setBooruScanQueued(booru, key, queued, rescan),
    onSettled: () => qc.invalidateQueries({ queryKey }),
  });
  const bulk = useMutation({
    mutationFn: ({ start, end }: { start: string; end: string }) => api.queueBooruScanRange(booru, start, end),
    onSettled: () => qc.invalidateQueries({ queryKey }),
  });
  const clearQueue = useMutation({
    mutationFn: () => api.clearBooruGapQueue(booru),
    onSettled: () => qc.invalidateQueries({ queryKey }),
  });
  const review = useMutation({
    mutationFn: ({ key, reviewed }: { key: string; reviewed: boolean }) => api.markBooruScanWindowReviewed(booru, key, reviewed),
    onSettled: () => qc.invalidateQueries({ queryKey }),
  });
  const posts = useInfiniteQuery({
    queryKey: ["booruScanPosts", booru, opened],
    queryFn: ({ pageParam }) => api.booruScanPosts(booru, opened, pageParam),
    enabled: !!opened,
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.length === 100 ? page.at(-1)?.sourceId : undefined,
  });
  const valid = windowStart(key, numeric) !== null && (numeric || key <= yesterday);
  const windows = status.data?.windows ?? [];
  const selected = windows.find((w) => w.key === key);
  const mutating = change.isPending || review.isPending || bulk.isPending || clearQueue.isPending;
  const byYear = !numeric && rangeMode === "year";
  const fullYear = /^\d{4}$/.test(year);
  const start = byYear && fullYear ? `${year}-01-01` : byYear ? "" : firstKey;
  const end = byYear && fullYear ? `${year}-12-31` : byYear ? "" : lastKey;
  const rangeStart = windowStart(start, numeric);
  const rangeEnd = windowStart(end, numeric);
  const count = rangeStart !== null && rangeEnd !== null && rangeEnd >= rangeStart && (numeric || end <= yesterday)
    ? (rangeEnd - rangeStart) / (numeric ? IDS_PER_WINDOW : DAY_MS) + 1 : 0;
  const title = (key: string, end = key) => numeric
    ? `${key}–${Number(end) + IDS_PER_WINDOW - 1}` : dateRangeLabel(key, end);
  const browse = (start: string) => (
    <Link className="btn small"
      to={`/boorus?${new URLSearchParams({ q: `cache:no ${numeric ? `id_range:${start}..${Number(start) + IDS_PER_WINDOW - 1}` : `date:${start}T00:00`}`, booru })}`}
      state={{ back: true }} onClick={onBrowse}
      aria-label={`Browse uncached posts in ${title(start)}`}>Find uncached</Link>
  );
  const row = (w: Window) => (
    <tr key={w.key}>
      <td>{title(w.key)}</td>
      <td>
        {w.state === "scanned" ? "Scanned" : w.state === "unscanned"
          ? (w.manualReviewed ? "Manually reviewed" : "Not scanned")
          : w.state === "paused" ? "Paused" : w.state === "partial" ? "Partial"
            : w.state === "queued" ? (w.page > 1 ? "In progress" : "Queued") : w.state}
        {w.manualReviewed && w.state !== "unscanned" && <p className="muted">Also marked reviewed</p>}
        {w.problem && <p className="muted">{w.problem}</p>}
        {w.state === "partial" && !w.problem && <p className="muted">Some returned IDs could not be matched.</p>}
      </td>
      <td>{w.cached.toLocaleString()} / {w.seen.toLocaleString()}</td>
      <td>{w.checks.toLocaleString()} / {w.emptyChecks.toLocaleString()}</td>
      <td>
        {w.state !== "scanned" && (
          <button className="btn small" type="button"
            disabled={mutating || (w.state !== "queued" && (!status.data?.enabled || (!numeric && w.key > yesterday)))}
            onClick={() => change.mutate({ key: w.key, queued: w.state !== "queued" })}>
            {w.state === "queued" ? "Pause" : w.state === "unscanned" ? "Queue scan" : "Resume"}
          </button>
        )}{" "}
        {w.state !== "unscanned" && <button className="btn small" type="button"
          disabled={mutating || !status.data?.enabled || (!numeric && w.key > yesterday)}
          onClick={() => change.mutate({ key: w.key, queued: true, rescan: true })}>
          Rescan
        </button>}{" "}
        {(w.state !== "scanned" || w.manualReviewed) && <button className="btn small" type="button"
          disabled={mutating || (!numeric && w.key > yesterday)} onClick={() => review.mutate({ key: w.key, reviewed: !w.manualReviewed })}>
          {w.manualReviewed ? "Undo review" : "Mark reviewed"}
        </button>}{" "}
        {windowStart(w.key, numeric) !== null && browse(w.key)}{" "}
        {!!w.seen && <button className="btn small" type="button" onClick={() => {
          setOpened((current) => current === w.key ? "" : w.key);
          void qc.invalidateQueries({ queryKey: ["booruScanPosts", booru, w.key] });
        }}>{opened === w.key ? "Hide posts" : "View posts"}</button>}
      </td>
    </tr>
  );
  const headers = <thead><tr><th>Window</th><th>Status</th><th>Saved / returned</th><th>Completed / empty</th><th>Actions</th></tr></thead>;
  return (
    <div className="small">
      <p>Review coverage by {numeric ? "500 numeric IDs" : "upload day (UTC)"}. A scanned window means the listing ended and every returned post was saved. It does not count deleted, hidden, or unassigned posts as gaps. Marking a window reviewed does not scan it or change its saved count. Completed / empty counts exclude errors and interrupted scans.</p>
      {!numeric && status.data && <p className="muted">
        Latest eligible upload day: {yesterday}. Next day becomes eligible {new Date(status.data.nextDayCutoff * 1000).toLocaleString()} (local time; 12:00 UTC safety cutoff). The server’s timezone is not confirmed.
      </p>}
      {numeric && <p className="muted">Sankaku lists legacy IDs here. Find uncached resolves them to current post IDs using the same paced lookup; a page can take time. Unmatched IDs are not guessed. Manual searches do not mark a window scanned.</p>}
      <form className="row gap wrap" onSubmit={(e) => {
        e.preventDefault();
        if (valid && status.data?.enabled && !mutating) change.mutate({ key, queued: true, rescan: selected?.state === "scanned" });
      }}>
        <label>{numeric ? "First ID in window" : "Upload day"}{" "}
          {numeric
            ? <input type="number" value={key} min={1} step={500} onChange={(e) => setKey(e.target.value)} required />
            : <input type="date" value={key} max={yesterday} onChange={(e) => setKey(e.target.value)} required />}
        </label>
        {numeric && valid && <span className="muted">{title(key)}</span>}
        <button className="btn small" disabled={!valid || !status.data?.enabled || mutating}>{selected?.state === "scanned" ? "Rescan" : "Queue scan"}</button>
        {valid && browse(key)}
        {(selected?.state !== "scanned" || selected.manualReviewed) && (
          <button className="btn small" type="button" disabled={!valid || !status.isSuccess || mutating}
            onClick={() => review.mutate({ key, reviewed: !selected?.manualReviewed })}>
            {selected?.manualReviewed ? "Undo review" : "Mark reviewed"}
          </button>
        )}
      </form>
      <details className="small">
        <summary>{numeric ? "Queue an ID range" : "Queue a date range or year"}</summary>
        <form className="row gap wrap" onSubmit={(e) => {
          e.preventDefault();
          if (count > 0 && count <= MAX_BULK_WINDOWS && status.data?.enabled && !mutating) bulk.mutate({ start, end });
        }}>
          {!numeric && <label>Period{" "}
            <select value={rangeMode} onChange={(e) => setRangeMode(e.target.value === "year" ? "year" : "range")}>
              <option value="range">Date range (UTC)</option><option value="year">Entire year (UTC)</option>
            </select>
          </label>}
          {byYear ? <label>Year{" "}
            <input value={year} onChange={(e) => setYear(e.target.value)} inputMode="numeric"
              pattern="[0-9]{4}" placeholder="2025" required />
          </label> : <>
            <label>{numeric ? "First window start" : "First upload day"}{" "}
              <input type={numeric ? "number" : "date"} min={numeric ? 1 : undefined}
                step={numeric ? IDS_PER_WINDOW : undefined} max={numeric ? undefined : yesterday}
                value={firstKey} onChange={(e) => setFirstKey(e.target.value)} required />
            </label>
            <label>{numeric ? "Last window start" : "Last upload day"}{" "}
              <input type={numeric ? "number" : "date"} min={numeric ? 1 : firstKey || undefined}
                step={numeric ? IDS_PER_WINDOW : undefined} max={numeric ? undefined : yesterday}
                value={lastKey} onChange={(e) => setLastKey(e.target.value)} required />
            </label>
          </>}
          {count > 0 && <span className="muted">{title(start, end)} · {count.toLocaleString()} windows</span>}
          <button className="btn small" disabled={!count || count > MAX_BULK_WINDOWS || !status.data?.enabled || mutating}>
            {bulk.isPending ? "Queuing…" : "Queue range"}
          </button>
        </form>
        <p className="muted">{numeric ? "Enter the aligned starts of both 500-ID windows." : "Both days are included. Only days past the safe cutoff can be queued."} Scans use the usual background pace.</p>
        {count > MAX_BULK_WINDOWS && <p className="muted">Choose at most {MAX_BULK_WINDOWS} windows per request.</p>}
        {bulk.isSuccess && <p role="status">{bulk.data.toLocaleString()} windows newly queued.</p>}
        {bulk.isError && <p className="err" role="alert">{String(bulk.error)}</p>}
      </details>
      {status.data && !status.data.enabled && <p className="muted">Enable background cache filling for this Booru to scan. Viewing existing coverage is local.</p>}
      {status.isError && <p className="err" role="alert">{String(status.error)}</p>}
      {change.isError && <p className="err" role="alert">{String(change.error)}</p>}
      {review.isError && <p className="err" role="alert">{String(review.error)}</p>}
      {windows.length >= 1_000 && <p className="muted">Showing up to 1,000 windows, including queued scans.</p>}
      {windows.some((w) => w.state === "queued") && <button className="btn small" type="button"
        disabled={mutating} onClick={async () => {
          if (await ask("Clear the active scan queue for this site? Pending scans will be paused so you can resume them later. Cached posts are kept.")) clearQueue.mutate();
        }}>Clear queue</button>}
      {clearQueue.isError && <p className="err" role="alert">{String(clearQueue.error)}</p>}
      {clearQueue.isSuccess && <p role="status">Paused {clearQueue.data.toLocaleString()} queued windows.</p>}
      <table className="table small booru-gap-table">
        {headers}
        <tbody>{groupWindows(windows, numeric).map((group) => {
          const first = group[0];
          if (group.length === 1) return row(first);
          const scanned = group.filter((w) => w.state === "scanned").length;
          const manual = group.length - scanned;
          const coverage = scanned && manual ? `${scanned} scanned, ${manual} manually reviewed`
            : scanned ? "Scanned" : "Manually reviewed";
          return <tr key={first.key}><td colSpan={5}>
            <details>
              <summary>{title(first.key, group.at(-1)!.key)} · {coverage} · {group.length} windows</summary>
              <table className="table small">{headers}<tbody>{group.map(row)}</tbody></table>
            </details>
          </td></tr>;
        })}</tbody>
      </table>
      {opened && <section>
        <h3>Posts in {title(opened)}</h3>
        {posts.isError && <p className="err" role="alert">{String(posts.error)}</p>}
        <ul>{posts.data?.pages.flatMap((page) => page.map((p) => (
          <li key={p.sourceId}>
            {p.postId
              ? <Link to={`/boorus?${new URLSearchParams({ q: `cache:yes id:${p.postId}`, booru })}`} state={{ back: true }} onClick={onBrowse}>{p.sourceId}</Link>
              : <>{p.sourceId} · {p.checked ? "No matching current post" : "Waiting for lookup"}</>}
          </li>
        )))}</ul>
        {posts.hasNextPage && <button className="btn small" type="button" disabled={posts.isFetching}
          onClick={() => void posts.fetchNextPage()}>Load more posts</button>}
      </section>}
    </div>
  );
}
