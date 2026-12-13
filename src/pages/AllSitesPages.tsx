import { useLocation, useNavigate } from "react-router-dom";
import { canGoBack, useBackspace } from "../lib/useBackspace";
import { useEffect, useMemo, useRef, useState } from "react";
import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { api, isTextOnly, ref, uniquePages, type FeedCursor, type MergedPost, type Post } from "../lib/api";
import { useUrlState } from "../lib/urlState";
import { usePersistent } from "../lib/usePersistent";
import { useDebounced } from "../lib/useDebounced";
import { useSites } from "../lib/site";
import { pagedProgress, useIndexStatus } from "../lib/indexStatus";
import { CreatorCard } from "../components/CreatorCard";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { Switch } from "../components/Switch";
import { notify } from "../components/Toasts";

/** The sites switched on in Settings, with their details. */
function useActiveSites() {
  const sites = useSites();
  return useMemo(() => (sites.data ?? []).filter((s) => s.enabled), [sites.data]);
}

/** Creators of every active site, one entry per creator. */
export function AllCreatorsPage() {
  const active = useActiveSites();
  const [urlQ, setUrlQ] = useUrlState("q");
  const [q, setQ] = useState(urlQ);
  const [service, setService] = useUrlState("service");
  const [sort, setSort] = useUrlState("sort", "favorited");
  const dq = useDebounced(q);
  useEffect(() => setUrlQ(dq), [dq, setUrlQ]);
  // A search opened from elsewhere (a booru tag's menu) fills the box.
  useEffect(() => {
    if (urlQ !== dq) setQ(urlQ);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [urlQ]);
  // Opened from a booru tag's menu: Backspace goes back there.
  const goBack = useNavigate();
  const opened = useLocation().state as { back?: boolean } | null;
  useBackspace(() => {
    if (canGoBack() && opened?.back) goBack(-1);
  });
  const searchBox = useRef<HTMLInputElement>(null);
  useEffect(() => searchBox.current?.focus({ preventScroll: true }), []);

  const subs = useQuery({ queryKey: ["subscriptions"], queryFn: api.subscriptions });
  const followed = useMemo(
    () => new Set((subs.data ?? []).map((s) => `${s.site}:${s.service}:${s.creatorId}`)),
    [subs.data],
  );
  // Every service an active site has (and shows).
  const services = useMemo(() => {
    const all = new Set<string>();
    for (const s of active) for (const sv of s.services) if (!s.hiddenServices.includes(sv)) all.add(sv);
    return [...all].sort();
  }, [active]);
  const liveOnly = active.filter((s) => !s.hasCreatorIndex);
  const index = useIndexStatus();
  const loading = liveOnly
    .map((s) => ({ s, idx: index.data?.find((i) => i.site === s.id) }))
    .filter((x) => x.idx && !x.idx.complete);

  const creators = useInfiniteQuery({
    queryKey: ["allCreators", dq, service, sort],
    queryFn: ({ pageParam }) =>
      api.searchAllCreators({ q: dq, service: service || undefined, sort, offset: pageParam, limit: 60 }),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
  });
  const items = uniquePages(creators.data?.pages, (c) => `${c.site}:${c.service}:${c.id}`);
  const total = creators.data?.pages[0]?.total;

  return (
    <div className="page">
      <header className="page-head">
        <h1>All sites: creators</h1>
        <div className="toolbar">
          <input
            className="search"
            placeholder="Search name or id…"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            ref={searchBox}
          />
          <select value={service} onChange={(e) => setService(e.target.value)}>
            <option value="">All services</option>
            {services.map((s) => (
              <option key={s} value={s}>
                {s}
              </option>
            ))}
          </select>
          <select value={sort} onChange={(e) => setSort(e.target.value)}>
            <option value="favorited">Most favorited</option>
            <option value="updated">Recently updated</option>
            <option value="indexed">Recently added</option>
            <option value="name">Name</option>
          </select>
        </div>
        <div className="muted small row gap wrap">
          {total != null && <span>{total.toLocaleString()} creators</span>}
          <span>
            · {active.map((s) => s.label).join(", ")} merged: a creator on several sites, or with linked accounts on other
            platforms, is one entry, opening the most recently updated copy (or the one with more posts)
          </span>
          {loading.map(({ s, idx }) => (
            <span key={s.id}>
              · {s.label} has no published creator list, so it's loaded slowly in the background the first time:{" "}
              {pagedProgress(idx!)} so far{idx!.refreshing ? " (loading)" : ""}. Searching also asks {s.label} directly.
            </span>
          ))}
        </div>
      </header>
      {creators.isError && <div className="error">{String(creators.error)}</div>}
      {creators.isLoading && (
        <div className="muted pad">
          <span className="spinner" /> Merging the sites' creator lists…
        </div>
      )}
      <div className="grid creators">
        {items.map((c) => (
          <CreatorCard
            key={`${c.site}:${c.service}:${c.id}`}
            c={c}
            sites={[c.site, ...c.copies.map((x) => x.site)]}
            services={[c.service, ...c.copies.map((x) => x.service)].filter((v, i, a) => a.indexOf(v) === i)}
            followed={c.copies.some((x) => followed.has(`${x.site}:${x.service}:${x.id}`))}
          />
        ))}
      </div>
      <InfiniteSentinel
        onVisible={() => creators.hasNextPage && !creators.isFetchingNextPage && creators.fetchNextPage()}
        disabled={!creators.hasNextPage}
      />
    </div>
  );
}

/** The post feeds of every active site, merged newest first. */
export function AllPostsPage() {
  const active = useActiveSites();
  const [search, setSearch] = useUrlState("q");
  const [q, setQ] = useState(search);
  const [tag, setTag] = useUrlState("tag");
  const [tagText, setTagText] = useState(tag);
  const tagSites = active.filter((s) => s.hasTagFeed);
  const tagFilter = tagSites.length ? tag : "";
  const noSearch = active.filter((s) => !s.hasPostSearch);

  const posts = useInfiniteQuery({
    queryKey: ["allFeed", search, tagFilter],
    queryFn: ({ pageParam }) =>
      api.allPosts({ q: search || undefined, tag: tagFilter || undefined }, pageParam),
    initialPageParam: null as FeedCursor | null,
    getNextPageParam: (last) => last.cursor ?? undefined,
  });
  const errors = posts.data?.pages[posts.data.pages.length - 1]?.errors ?? [];
  const [hideText, setHideText] = usePersistent("hideTextOnly", false);
  // The same post can come again from a later page (another site's copy).
  const all = useMemo(() => {
    const seen = new Set<string>();
    const out: MergedPost[] = [];
    for (const page of posts.data?.pages ?? []) {
      for (const p of page.items) {
        const k = `${p.service}:${p.id}`;
        if (!seen.has(k)) {
          seen.add(k);
          out.push(p);
        }
      }
    }
    return out;
  }, [posts.data]);
  const items = hideText ? all.filter((p) => !isTextOnly(p)) : all;
  const dl = useMutation({
    mutationFn: (p: Post) => api.downloadPost(ref(p.site, p.service, p.creatorId), p.id),
    onSuccess: (n) => notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"}` : "Nothing to download: everything is on disk or already in the queue"),
    onError: (e) => notify(String(e), "err"),
  });

  return (
    <div className="page">
      <header className="page-head">
        <h1>All sites: posts</h1>
        <form
          className="toolbar"
          onSubmit={(e) => {
            e.preventDefault();
            setSearch(q.trim());
            setTag(tagText.trim());
          }}
        >
          <input
            className="search"
            placeholder="Search posts: title, post ID or date (3+ characters)…"
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
          {tagSites.length > 0 && (
            <input
              className={`tag-input ${tag ? "active-filter" : ""}`}
              placeholder="Tag…"
              title={`Only posts with this tag (${tagSites.map((s) => s.label).join(", ")}: the other sites have no tag feed)`}
              value={tagText}
              onChange={(e) => {
                setTagText(e.target.value);
                if (!e.target.value) setTag("");
              }}
            />
          )}
          <button className="btn">Search</button>
          <Switch checked={hideText} onChange={setHideText} label="Hide text-only" title="Hide posts without any images, videos or files" />
        </form>
        <div className="muted small">
          {active.map((s) => s.label).join(", ")} merged, newest first. A post on several sites is listed once, from the
          site with the most files.
          {tagFilter && tagSites.length < active.length && <> With a tag, only {tagSites.map((s) => s.label).join(", ")}.</>}
        </div>
      </header>
      {search && noSearch.length > 0 && (
        <div className="muted small pad">
          {noSearch.map((s) => s.label).join(", ")} can't search all of its posts, so for{" "}
          {noSearch.length === 1 ? "it" : "them"} this searches the posts StashDDL has already seen.
        </div>
      )}
      {errors.length > 0 && <div className="error">Not loaded this time: {errors.join("; ")}</div>}
      {posts.isError && <div className="error">{String(posts.error)}</div>}
      {posts.isLoading && <div className="muted pad"><span className="spinner" /> Loading…</div>}
      <div className="grid posts">
        {items.map((p) => (
          <PostCard
            key={`${p.service}:${p.id}`}
            post={p}
            sites={[p.site, ...p.alsoOn]}
            showCreator
            onDownload={(p) => dl.mutate(p)}
          />
        ))}
      </div>
      <InfiniteSentinel
        onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
        disabled={!posts.hasNextPage}
      />
    </div>
  );
}
