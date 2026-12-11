import { useEffect, useState } from "react";
import { BooruError } from "../components/BooruError";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type BooruKey, type BooruListed } from "../lib/api";
import { useUrlState } from "../lib/urlState";
import { BooruPostGrid, canQueueBooru, toldQueued, useBoorus } from "../components/Boorus";
import { notify } from "../components/Toasts";
import { TagInput } from "../components/TagInput";

/**
 * Browse the boorus by tags: every booru that is on (merged, each file once
 * by MD5) or one of them. Downloads go under the creator whose booru search
 * is one of the post's tags, or else under the search.
 */
export function BoorusPage() {
  const qc = useQueryClient();
  const { sites: all, label } = useBoorus();
  // Only the boorus that are on (Settings → Boorus).
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: 60_000 });
  const sites = all.filter((b) => settings.data?.boorus.sites[b.key]?.enabled);
  const [q, setQ] = useUrlState("q");
  const [only, setOnly] = useUrlState("booru");
  const [text, setText] = useState(q);
  useEffect(() => setText(q), [q]);
  const postsKey = ["booruBrowse", q, only];
  const posts = useInfiniteQuery({
    queryKey: postsKey,
    queryFn: ({ pageParam }) => api.booruBrowse(q, only || null, pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? undefined,
    enabled: !!q.trim(),
    staleTime: 300_000,
  });
  const listed: BooruListed[] = posts.data?.pages.flatMap((pg) => pg.items) ?? [];
  const queueListed = useMutation({
    mutationFn: () =>
      api.queueBooruBrowse(
        q,
        listed.filter(canQueueBooru),
      ),
    onSuccess: (r) => {
      toldQueued(r, only ? label(only as BooruKey) : "the boorus");
      qc.invalidateQueries({ queryKey: postsKey });
    },
    onError: (e) => notify(String(e), "err"),
  });
  return (
    <div className="page">
      <div className="page-head">
        <h1>Boorus</h1>
      </div>
      <div className="toolbar booru-toolbar">
        <form
          className="row gap"
          onSubmit={(e) => {
            e.preventDefault();
            setQ(text.trim());
          }}
        >
          <TagInput
            value={text}
            onChange={setText}
            booru={only}
            placeholder="Tags (as on the boorus, e.g. some_artist rating:safe)…"
            autoFocus
          />
          <select value={only} onChange={(e) => setOnly(e.target.value)} title="Which booru to search">
            <option value="">All boorus (each file once)</option>
            {sites.map((b) => (
              <option key={b.key} value={b.key}>
                {b.label}
              </option>
            ))}
          </select>
          <button className="btn small" type="submit">
            Search
          </button>
        </form>
        {listed.length > 0 && (
          <button
            className="btn small"
            onClick={() => queueListed.mutate()}
            disabled={queueListed.isPending}
            title="Download the original file of every listed post (not blacklisted ones, nor ones already downloaded or queued). Each goes under the creator whose booru search is one of its tags, or else under this search."
          >
            {queueListed.isPending ? "Queuing…" : "⬇ Download all listed"}
          </button>
        )}
      </div>
      {!q.trim() && (
        <div className="muted pad">
          Search the boorus that are on (Settings → Boorus) by their tags. With "All boorus" the same file is shown once, with
          the other boorus' posts as small icons.
        </div>
      )}
      {posts.isError && <BooruError error={posts.error} onRetry={() => void posts.refetch()} />}
      {posts.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Searching…
        </div>
      )}
      {q.trim() && (
        <BooruPostGrid postsKey={postsKey} posts={posts} queue={(ps) => api.queueBooruBrowse(q, ps)} />
      )}
    </div>
  );
}
