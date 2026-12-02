import { useState } from "react";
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
  const [q, setQ] = useState("");
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState("");

  const posts = useInfiniteQuery({
    queryKey: ["feed", site, search, sort],
    queryFn: ({ pageParam }) => api.posts(site, { offset: pageParam, q: search || undefined, sort: sort || undefined }),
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
        <h1>{info?.label} posts</h1>
        <form
          className="toolbar"
          onSubmit={(e) => {
            e.preventDefault();
            setSearch(q.trim());
          }}
        >
          <input className="search" placeholder="Search posts (3+ characters)…" value={q} onChange={(e) => setQ(e.target.value)} />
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
