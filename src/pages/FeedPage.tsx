import { useState } from "react";
import { useUrlState } from "../lib/urlState";
import { useParams } from "react-router-dom";
import { useInfiniteQuery, useMutation } from "@tanstack/react-query";
import { api, isTextOnly, ref, uniquePages, type Post } from "../lib/api";
import { usePersistent } from "../lib/usePersistent";
import { Switch } from "../components/Switch";
import { isSiteId, useSite } from "../lib/site";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { notify } from "../components/Toasts";

/** Site-wide recent posts / post search. */
export function FeedPage() {
  const { site: raw } = useParams();
  const site = isSiteId(raw) ? raw : "kemono";
  const info = useSite(site);
  // Search and filters live in the URL, so coming back here restores them.
  const [search, setSearch] = useUrlState("q");
  const [q, setQ] = useState(search);
  const [sort, setSort] = useUrlState("sort");
  const [kindParam, setKind] = useUrlState("kind", "posts");
  const kind: "posts" | "dms" = kindParam === "dms" ? "dms" : "posts";
  const dms = kind === "dms" && !!info?.hasDms;

  const posts = useInfiniteQuery({
    queryKey: ["feed", site, search, sort, dms],
    queryFn: ({ pageParam }) => api.posts(site, { offset: pageParam, q: search || undefined, sort: sort || undefined, dms }),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
  });
  const [hideText, setHideText] = usePersistent("hideTextOnly", false);
  const all = uniquePages(posts.data?.pages, (p) => `${p.service}:${p.creatorId}:${p.id}`);
  const items = hideText ? all.filter((p) => !isTextOnly(p)) : all;
  const dl = useMutation({
    mutationFn: (p: Post) => api.downloadPost(ref(p.site, p.service, p.creatorId), p.id),
    onSuccess: (n) => notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"}` : "Nothing to download: everything is on disk or already in the queue"),
    onError: (e) => notify(String(e), "err"),
  });

  return (
    <div className="page">
      <header className="page-head">
        <h1>
          {info?.label} {dms ? "DMs" : "posts"}
        </h1>
        {info?.hasDms && (
          <div className="tabs">
            <button className={!dms ? "active" : ""} onClick={() => setKind("posts")}>
              Posts
            </button>
            <button className={dms ? "active" : ""} onClick={() => setKind("dms")}>
              DMs
            </button>
          </div>
        )}
        <form
          className="toolbar"
          onSubmit={(e) => {
            e.preventDefault();
            setSearch(q.trim());
          }}
        >
          <input className="search" placeholder={dms ? "Search DMs (3+ characters)…" : "Search posts: title, post ID or date (3+ characters)…"} value={q} onChange={(e) => setQ(e.target.value)} />
          <button className="btn">Search</button>
          <Switch checked={hideText} onChange={setHideText} label="Hide text-only" title="Hide posts without any images, videos or files" />
          {site === "cumst" && (
            <select value={sort} onChange={(e) => setSort(e.target.value)}>
              <option value="">Recent</option>
              <option value="popular">Popular</option>
              <option value="videos">Most videos</option>
              <option value="attachments">Most media</option>
            </select>
          )}
        </form>
      </header>
      {search && info && !info.hasPostSearch && (
        <div className="muted small pad">
          {info.label} can't search all of its posts, so this searches the posts StashDDL has already seen (followed,
          browsed and downloaded creators). To search everything a creator posted, use the search on their page.
        </div>
      )}
      {posts.isError && <div className="error">{String(posts.error)}</div>}
      {posts.isLoading && <div className="muted pad"><span className="spinner" /> Loading…</div>}
      <div className="grid posts">
        {items.map((p) => (
          <PostCard key={`${p.service}:${p.creatorId}:${p.id}`} post={p} showCreator onDownload={(p) => dl.mutate(p)} />
        ))}
      </div>
      <InfiniteSentinel
        onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
        disabled={!posts.hasNextPage}
      />
    </div>
  );
}
