import { useEffect, useState } from "react";
import { RevealHeader } from "../components/RevealHeader";
import { BooruError } from "../components/BooruError";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type BooruKey, type BooruListed } from "../lib/api";
import { applyBooruSearchToGaps } from "../lib/booruGaps";
import { booruCacheSearch } from "../lib/booruCacheSearch";
import { useUrlState } from "../lib/urlState";
import { ask } from "../lib/ask";
import { useLocation, useNavigate } from "react-router-dom";
import { BooruPostGrid, canQueueBooru, toldQueued, useBoorus } from "../components/Boorus";
import { notify } from "../components/Toasts";
import { TagInput } from "../components/TagInput";
import { BooruSelect } from "../components/BooruSelect";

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
  const [q] = useUrlState("q");
  const navigate = useNavigate();
  const location = useLocation();
  // Each search is a page of its own: Backspace goes back to the one before.
  const setQ = (v: string) => {
    if (v === q && !direct) {
      if (booruCacheSearch(q).cache) void qc.resetQueries({ queryKey: postsKey, exact: true });
      return;
    }
    const next = new URLSearchParams(location.search);
    if (v) next.set("q", v);
    else next.delete("q");
    navigate(`/boorus?${next}`, { state: { back: true } });
  };
  const [only, setOnly] = useUrlState("booru");
  const [text, setText] = useState(q);
  useEffect(() => setText(q), [q]);
  const { cache, terms } = booruCacheSearch(q);
  const direct = !!only && !cache && /^id:[a-zA-Z0-9]+$/.test(terms);
  const queueName = cache ? terms || "Booru cache search" : q;
  // A live uncached search is classified just before each page is persisted.
  // Don't refetch earlier pages automatically after those rows become cached.
  const gapSearch = cache === "cache:no";
  const postsKey = ["booruBrowse", q, only, ...((gapSearch || direct) ? [location.key] : [])];
  const posts = useInfiniteQuery({
    queryKey: postsKey,
    queryFn: async ({ pageParam }) => {
      const page = await api.booruBrowse(q, only || null, pageParam);
      if (cache !== "cache:yes") await applyBooruSearchToGaps(qc, page.items);
      return page;
    },
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? undefined,
    enabled: !!q.trim(),
    staleTime: gapSearch ? Infinity : 300_000,
  });
  const listed: BooruListed[] = posts.data?.pages.flatMap((pg) => pg.items) ?? [];
  const queueListed = useMutation({
    mutationFn: (eligible: BooruListed[]) => api.queueBooruBrowse(queueName, eligible),
    onSuccess: (r) => {
      toldQueued(r, only ? label(only as BooruKey) : "the boorus");
      if (!gapSearch) qc.invalidateQueries({ queryKey: postsKey });
    },
    onError: (e) => notify(String(e), "err"),
  });
  return (
    <div className="page">
      <RevealHeader>
      <div className="page-head">
        <h1>Boorus</h1>
      </div>
      <div className="toolbar booru-toolbar">
        <form
          className="row gap"
          onSubmit={async (e) => {
            e.preventDefault();
            const value = text.trim();
            if (/^https?:\/\//i.test(value)) {
              try {
                const link = await api.booruLink(value);
                if (link) {
                  navigate(`/boorus?${new URLSearchParams({ q: link[1], booru: link[0] })}`, { state: { back: true } });
                  return;
                }
                notify("That is not a recognized Booru post or search URL.", "err");
              } catch (error) { notify(String(error), "err"); }
              return;
            }
            setQ(value);
          }}
        >
          <TagInput
            value={text}
            onChange={setText}
            booru={only}
            placeholder="Tags, post URL, or id:123…"
            autoFocus
            cacheFilters
          />
          <BooruSelect value={only} onChange={setOnly} sites={sites} allLabel="All boorus" />
          <button className="btn small" type="submit">
            Search
          </button>
        </form>
        {!direct && listed.length > 0 && (
          <button
            className="btn small"
            onClick={async () => {
              const eligible = listed.filter(canQueueBooru);
              const board = only ? label(only as BooruKey) : "all boorus";
              if (await ask(`Queue downloads for the currently listed results on ${board}? ${eligible.length.toLocaleString()} eligible before deduplication.`)) {
                queueListed.mutate(eligible);
              }
            }}
            disabled={queueListed.isPending}
            title="Download the original file of every listed post (not blacklisted ones, nor ones already downloaded or queued). Each goes under the creator whose booru search is one of its tags, or else under this search."
          >
            {queueListed.isPending ? "Queuing…" : "⬇ Download all listed"}
          </button>
        )}
      </div>
      </RevealHeader>
      {only === "sankaku" && /^id_range:\d+(?:\.\.\d+)?$/.test(terms) && <p className="small muted">
        Resolving a legacy numeric range to current post IDs at Sankaku's regular request pace. A page can take several minutes; unresolved IDs are not shown or counted as scanned.
      </p>}
      {!q.trim() && (
        <div className="muted pad">
          Search the boorus that are on (Settings → Boorus) by their tags. With "All boorus" the same file is shown once, with
          the other boorus' posts as small icons.
        </div>
      )}
      {cache && <p className="muted small">
        {cache === "cache:yes" ? "Searching the local Booru cache only." :
          "Showing live results that were not cached when each page was loaded. This filter needs the site and a missing ID may not be a live post."}
      </p>}
      {posts.isError && <BooruError error={posts.error} onRetry={() => void (gapSearch && posts.isFetchNextPageError ? posts.fetchNextPage() : posts.refetch())} />}
      {posts.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Searching…
        </div>
      )}
      {q.trim() && (
        <BooruPostGrid postsKey={postsKey} posts={posts} keepLiveCachePages={gapSearch} directPost={direct} queue={(ps) => api.queueBooruBrowse(queueName, ps)} />
      )}
    </div>
  );
}
