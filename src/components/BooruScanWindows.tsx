import { useState } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { api } from "../lib/api";

type Window = Awaited<ReturnType<typeof api.booruScanStatus>>["windows"][number];
const DAY_MS = 86_400_000;
const IDS_PER_WINDOW = 500;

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

export function BooruScanWindows({ booru }: { booru: string }) {
  const numeric = booru === "sankaku";
  const yesterday = new Date(Date.now() - DAY_MS).toISOString().slice(0, 10);
  const [key, setKey] = useState(numeric ? "1" : yesterday);
  const [opened, setOpened] = useState("");
  const qc = useQueryClient();
  const queryKey = ["booruScanStatus", booru];
  const status = useQuery({ queryKey, queryFn: () => api.booruScanStatus(booru), refetchInterval: 5_000 });
  const change = useMutation({
    mutationFn: ({ key, queued }: { key: string; queued: boolean }) => api.setBooruScanQueued(booru, key, queued),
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
  const mutating = change.isPending || review.isPending;
  const title = (key: string, end = key) => numeric
    ? `${key}–${Number(end) + IDS_PER_WINDOW - 1}` : key === end ? key : `${key} – ${end}`;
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
      <td>
        {w.state !== "scanned" && (
          <button className="btn small" type="button"
            disabled={mutating || (w.state !== "queued" && !status.data?.enabled)}
            onClick={() => change.mutate({ key: w.key, queued: w.state !== "queued" })}>
            {w.state === "queued" ? "Pause" : w.state === "unscanned" ? "Queue scan" : "Resume"}
          </button>
        )}{" "}
        {(w.state !== "scanned" || w.manualReviewed) && <button className="btn small" type="button"
          disabled={mutating} onClick={() => review.mutate({ key: w.key, reviewed: !w.manualReviewed })}>
          {w.manualReviewed ? "Undo review" : "Mark reviewed"}
        </button>}{" "}
        {!!w.seen && <button className="btn small" type="button" onClick={() => {
          setOpened((current) => current === w.key ? "" : w.key);
          void qc.invalidateQueries({ queryKey: ["booruScanPosts", booru, w.key] });
        }}>{opened === w.key ? "Hide posts" : "View posts"}</button>}
      </td>
    </tr>
  );
  const headers = <thead><tr><th>Window</th><th>Status</th><th>Saved / returned</th><th>Actions</th></tr></thead>;
  return (
    <div className="small">
      <p>Review coverage by {numeric ? "500 numeric IDs" : "upload day (UTC)"}. A scanned window means the listing ended and every returned post was saved. It does not count deleted, hidden, or unassigned posts as gaps. Marking a window reviewed does not scan it or change its saved count.</p>
      {numeric && <p className="muted">Sankaku lists legacy IDs here. Argonaut resolves them to current post IDs at the regular crawl pace; unmatched records stay partial.</p>}
      <form className="row gap wrap" onSubmit={(e) => {
        e.preventDefault();
        if (valid && status.data?.enabled && !mutating) change.mutate({ key, queued: true });
      }}>
        <label>{numeric ? "First ID in window" : "Upload day"}{" "}
          {numeric
            ? <input type="number" value={key} min={1} step={500} onChange={(e) => setKey(e.target.value)} required />
            : <input type="date" value={key} max={yesterday} onChange={(e) => setKey(e.target.value)} required />}
        </label>
        {numeric && valid && <span className="muted">{title(key)}</span>}
        <button className="btn small" disabled={!valid || !status.data?.enabled || mutating}>Queue scan</button>
        {(selected?.state !== "scanned" || selected.manualReviewed) && (
          <button className="btn small" type="button" disabled={!valid || !status.isSuccess || mutating}
            onClick={() => review.mutate({ key, reviewed: !selected?.manualReviewed })}>
            {selected?.manualReviewed ? "Undo review" : "Mark reviewed"}
          </button>
        )}
      </form>
      {status.data && !status.data.enabled && <p className="muted">Enable background cache filling for this Booru to scan. Viewing existing coverage is local.</p>}
      {status.isError && <p className="err" role="alert">{String(status.error)}</p>}
      {change.isError && <p className="err" role="alert">{String(change.error)}</p>}
      {review.isError && <p className="err" role="alert">{String(review.error)}</p>}
      <table className="table small booru-gap-table">
        {headers}
        <tbody>{groupWindows(windows, numeric).map((group) => {
          const first = group[0];
          if (group.length === 1) return row(first);
          const scanned = group.filter((w) => w.state === "scanned").length;
          const manual = group.length - scanned;
          const coverage = scanned && manual ? `${scanned} scanned, ${manual} manually reviewed`
            : scanned ? "Scanned" : "Manually reviewed";
          return <tr key={first.key}><td colSpan={4}>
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
              ? <Link to={`/boorus?${new URLSearchParams({ q: `cache:yes id:${p.postId}`, booru })}`}>{p.sourceId}</Link>
              : <>{p.sourceId} · {p.checked ? "No matching current post" : "Waiting for lookup"}</>}
          </li>
        )))}</ul>
        {posts.hasNextPage && <button className="btn small" type="button" disabled={posts.isFetching}
          onClick={() => void posts.fetchNextPage()}>Load more posts</button>}
      </section>}
    </div>
  );
}
