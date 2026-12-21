import { useState } from "react";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { api } from "../lib/api";

export function BooruScanWindows({ booru }: { booru: string }) {
  const numeric = booru === "sankaku";
  const yesterday = new Date(Date.now() - 86_400_000).toISOString().slice(0, 10);
  const [key, setKey] = useState(numeric ? "1" : yesterday);
  const [opened, setOpened] = useState("");
  const qc = useQueryClient();
  const queryKey = ["booruScanStatus", booru];
  const status = useQuery({ queryKey, queryFn: () => api.booruScanStatus(booru), refetchInterval: 5_000 });
  const change = useMutation({
    mutationFn: ({ key, queued }: { key: string; queued: boolean }) => api.setBooruScanQueued(booru, key, queued),
    onSettled: () => qc.invalidateQueries({ queryKey }),
  });
  const posts = useInfiniteQuery({
    queryKey: ["booruScanPosts", booru, opened],
    queryFn: ({ pageParam }) => api.booruScanPosts(booru, opened, pageParam),
    enabled: !!opened,
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.length === 100 ? page.at(-1)?.sourceId : undefined,
  });
  const low = Number(key);
  const valid = numeric ? Number.isSafeInteger(low) && low > 0 && low <= Number.MAX_SAFE_INTEGER - 500 &&
    (low - 1) % 500 === 0 : !!key && key <= yesterday;
  const title = (key: string) => numeric ? `${key}–${Number(key) + 499}` : key;
  return (
    <div className="small">
      <p>Review coverage by {numeric ? "500 numeric IDs" : "upload day (UTC)"}. A scanned window means the listing ended and every returned post was saved. It does not count deleted, hidden, or unassigned posts as gaps.</p>
      {numeric && <p className="muted">Sankaku lists legacy IDs here. Argonaut resolves them to current post IDs at the regular crawl pace; unmatched records stay partial.</p>}
      <form className="row gap wrap" onSubmit={(e) => {
        e.preventDefault();
        if (valid && status.data?.enabled && !change.isPending) change.mutate({ key, queued: true });
      }}>
        <label>{numeric ? "First ID in window" : "Upload day"}{" "}
          {numeric
            ? <input type="number" value={key} min={1} step={500} onChange={(e) => setKey(e.target.value)} required />
            : <input type="date" value={key} max={yesterday} onChange={(e) => setKey(e.target.value)} required />}
        </label>
        {numeric && valid && <span className="muted">{title(key)}</span>}
        <button className="btn small" disabled={!valid || !status.data?.enabled || change.isPending}>Queue scan</button>
      </form>
      {status.data && !status.data.enabled && <p className="muted">Enable background cache filling for this Booru to scan. Viewing existing coverage is local.</p>}
      {status.isError && <p className="err" role="alert">{String(status.error)}</p>}
      {change.isError && <p className="err" role="alert">{String(change.error)}</p>}
      <table className="table small booru-gap-table">
        <thead><tr><th>Window</th><th>Status</th><th>Saved / returned</th><th>Actions</th></tr></thead>
        <tbody>{status.data?.windows.map((w) => (
          <tr key={w.key}>
            <td>{title(w.key)}</td>
            <td>
              {w.state === "scanned" ? "Scanned" : w.state === "paused" ? "Paused" :
                w.state === "partial" ? "Partial" : w.page > 1 ? "In progress" : "Queued"}
              {w.problem && <p className="muted">{w.problem}</p>}
              {w.state === "partial" && !w.problem && <p className="muted">Some returned IDs could not be matched.</p>}
            </td>
            <td>{w.cached.toLocaleString()} / {w.seen.toLocaleString()}</td>
            <td>
              {w.state !== "scanned" && (
                <button className="btn small" type="button"
                  disabled={change.isPending || (w.state !== "queued" && !status.data?.enabled)}
                  onClick={() => change.mutate({ key: w.key, queued: w.state !== "queued" })}>
                  {w.state === "queued" ? "Pause" : "Resume"}
                </button>
              )}{" "}
              {!!w.seen && <button className="btn small" type="button" onClick={() => {
                setOpened((current) => current === w.key ? "" : w.key);
                void qc.invalidateQueries({ queryKey: ["booruScanPosts", booru, w.key] });
              }}>{opened === w.key ? "Hide posts" : "View posts"}</button>}
            </td>
          </tr>
        ))}</tbody>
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
