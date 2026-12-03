import { useEffect, useState } from "react";
import { useUrlState } from "../lib/urlState";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type SiteId } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatRelative } from "../lib/media";
import { useSites } from "../lib/site";
import { CreatorCard } from "../components/CreatorCard";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";

type Tab = "creators" | "posts";

function useDebounced<T>(v: T, ms = 250): T {
  const [d, setD] = useState(v);
  useEffect(() => {
    const t = setTimeout(() => setD(v), ms);
    return () => clearTimeout(t);
  }, [v, ms]);
  return d;
}

/** Everything downloaded, followed or not. */
export function LibraryPage() {
  const qc = useQueryClient();
  const sites = useSites();
  const [tab, setTab] = useState<Tab>(() => (localStorageGet("libraryTab") as Tab) || "creators");
  // Search and filters live in the URL, so coming back here restores them.
  const [siteParam, setSiteParam] = useUrlState("site", "all");
  const site = siteParam as SiteId | "all";
  const setSite = (s: SiteId | "all") => setSiteParam(s);
  const [urlQ, setUrlQ] = useUrlState("q");
  const [q, setQ] = useState(urlQ);
  const [sort, setSort] = useUrlState("sort", "recent");
  const dq = useDebounced(q);
  useEffect(() => setUrlQ(dq), [dq, setUrlQ]);

  useEffect(() => localStorageSet("libraryTab", tab), [tab]);
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["libraryCreators"] });
    qc.invalidateQueries({ queryKey: ["libraryPosts"] });
  };
  useTauriEvent("download-status", refresh);

  const creators = useQuery({
    queryKey: ["libraryCreators", site, dq, sort],
    queryFn: () => api.libraryCreators(site, dq, sort),
    enabled: tab === "creators",
  });
  const posts = useInfiniteQuery({
    queryKey: ["libraryPosts", site, dq],
    queryFn: ({ pageParam }) => api.libraryPosts(site, dq, pageParam),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
    enabled: tab === "posts",
  });
  const postItems = posts.data?.pages.flatMap((p) => p.items) ?? [];
  const list = creators.data ?? [];
  const totals = list.reduce((a, c) => ({ bytes: a.bytes + c.bytes, files: a.files + c.files, posts: a.posts + c.posts }), {
    bytes: 0,
    files: 0,
    posts: 0,
  });

  return (
    <div className="page">
      <header className="page-head">
        <h1>Downloaded</h1>
        <div className="tabs">
          <button className={tab === "creators" ? "active" : ""} onClick={() => setTab("creators")}>
            Creators
          </button>
          <button className={tab === "posts" ? "active" : ""} onClick={() => setTab("posts")}>
            Posts
          </button>
        </div>
        <div className="toolbar">
          <input
            className="search"
            placeholder={tab === "creators" ? "Search downloaded creators…" : "Search titles or creators…"}
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
          <select value={site} onChange={(e) => setSite(e.target.value as SiteId | "all")}>
            <option value="all">All sites</option>
            {sites.data?.map((s) => (
              <option key={s.id} value={s.id}>
                {s.label}
              </option>
            ))}
          </select>
          {tab === "creators" && (
            <select value={sort} onChange={(e) => setSort(e.target.value)}>
              <option value="recent">Recently downloaded</option>
              <option value="size">Largest</option>
              <option value="files">Most files</option>
              <option value="name">Name</option>
            </select>
          )}
        </div>
        {tab === "creators" && creators.data && (
          <div className="muted small">
            {list.length} creators · {totals.posts.toLocaleString()} posts · {totals.files.toLocaleString()} files ·{" "}
            {formatBytes(totals.bytes)} on disk
          </div>
        )}
        {tab === "posts" && posts.data && (
          <div className="muted small">{(posts.data.pages[0]?.total ?? 0).toLocaleString()} posts with files on disk</div>
        )}
      </header>

      {tab === "creators" && (
        <>
          {creators.isLoading && <div className="muted pad"><span className="spinner" /> Reading the library…</div>}
          {creators.isError && <div className="error">{String(creators.error)}</div>}
          {creators.data && list.length === 0 && <div className="empty">Nothing downloaded yet{q ? " matches that search" : ""}.</div>}
          <div className="grid creators">
            {list.map((lc) => (
              <CreatorCard
                key={`${lc.creator.site}:${lc.creator.service}:${lc.creator.id}`}
                c={lc.creator}
                followed={lc.followed}
                extra={
                  <div className="muted small">
                    {lc.posts.toLocaleString()} posts · {formatBytes(lc.bytes)}
                    {lc.lowqFiles > 0 && <span className="warn-text"> · {lc.lowqFiles} LQ</span>}
                    <div>
                      {lc.creator.site} · last download {formatRelative(lc.lastDownload)}
                    </div>
                  </div>
                }
              />
            ))}
          </div>
        </>
      )}

      {tab === "posts" && (
        <>
          {posts.isLoading && <div className="muted pad"><span className="spinner" /> Reading the library…</div>}
          {posts.isError && <div className="error">{String(posts.error)}</div>}
          {posts.data && postItems.length === 0 && <div className="empty">Nothing downloaded yet{q ? " matches that search" : ""}.</div>}
          <div className="grid posts">
            {postItems.map((lp) => (
              <PostCard
                key={`${lp.post.site}:${lp.post.service}:${lp.post.creatorId}:${lp.post.id}`}
                post={lp.post}
                state={lp.state ?? undefined}
                showCreator
              />
            ))}
          </div>
          <InfiniteSentinel
            onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
            disabled={!posts.hasNextPage}
          />
        </>
      )}
    </div>
  );
}

function localStorageGet(k: string): string | null {
  try {
    return localStorage.getItem(k);
  } catch {
    return null;
  }
}
function localStorageSet(k: string, v: string) {
  try {
    localStorage.setItem(k, v);
  } catch {
    /* ignore */
  }
}
