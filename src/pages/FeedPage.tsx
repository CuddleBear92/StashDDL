import { useState } from "react";
import { RevealHeader } from "../components/RevealHeader";
import { useUrlState } from "../lib/urlState";
import { useParams } from "react-router-dom";
import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { api, isTextOnly, ref, uniquePages, type Post, type SiteId } from "../lib/api";
import { AllPostsPage } from "./AllSitesPages";
import { usePersistent } from "../lib/usePersistent";
import { Switch } from "../components/Switch";
import { isSiteId, useSite } from "../lib/site";
import { PostCard } from "../components/PostCard";
import { BrowseFilesGrid } from "../components/BrowseFilesGrid";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { notify } from "../components/Toasts";

/** Site-wide recent posts / post search. */
export function FeedPage({ files = false }: { files?: boolean }) {
  const { site: raw } = useParams();
  if (raw === "all") return <AllPostsPage key={String(files)} files={files} />;
  return <SiteFeedPage key={`${raw}:${files}`} site={isSiteId(raw) ? raw : "kemono"} files={files} />;
}

function SiteFeedPage({ site, files }: { site: SiteId; files: boolean }) {
  const info = useSite(site);
  // Search and filters live in the URL, so coming back here restores them.
  const [search, setSearch] = useUrlState("q");
  const [q, setQ] = useState(search);
  const [sort, setSort] = useUrlState("sort");
  const [tag, setTag] = useUrlState("tag");
  const [tagText, setTagText] = useState(tag);
  const siteTags = useQuery({
    queryKey: ["siteTags", site],
    queryFn: () => api.siteTags(site),
    enabled: !!info?.hasTagFeed,
    staleTime: 6 * 3600_000,
  });
  const tagFilter = info?.hasTagFeed ? tag : "";
  const [kindParam, setKind] = useUrlState("kind", "posts");
  const kind: "posts" | "dms" = kindParam === "dms" ? "dms" : "posts";
  const dms = !files && kind === "dms" && !!info?.hasDms;

  const posts = useInfiniteQuery({
    queryKey: ["feed", site, search, sort, dms, tagFilter],
    queryFn: ({ pageParam }) =>
      api.posts(site, { offset: pageParam, q: search || undefined, sort: sort || undefined, dms, tag: tagFilter || undefined }),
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
      <RevealHeader>
      <header className="page-head">
        <h1>
          {info?.label} {files ? "files" : dms ? "DMs" : "posts"}
        </h1>
        {!files && info?.hasDms && (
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
            setTag(tagText.trim());
          }}
        >
          <input className="search" placeholder={dms ? "Search DMs (3+ characters)…" : "Search posts: title, post ID or date (3+ characters)…"} value={q} onChange={(e) => setQ(e.target.value)} />
          {info?.hasTagFeed && !dms && (
            <>
              <input
                className={`tag-input ${tag ? "active-filter" : ""}`}
                list={`site-tags-${site}`}
                placeholder="Tag…"
                title="Only posts with this tag (pick one of the site's most used tags, or type any tag)"
                value={tagText}
                onChange={(e) => {
                  const v = e.target.value;
                  setTagText(v);
                  // Picked from the list: apply right away.
                  if (siteTags.data?.some((t) => t.tag === v)) setTag(v);
                  if (!v) setTag("");
                }}
              />
              <datalist id={`site-tags-${site}`}>
                {siteTags.data?.map((t) => (
                  <option key={t.tag} value={t.tag}>
                    {t.label} ({t.count.toLocaleString()})
                  </option>
                ))}
              </datalist>
            </>
          )}
          <button className="btn">Search</button>
          {!files && <Switch checked={hideText} onChange={setHideText} label="Hide text-only" title="Hide posts without any images, videos or files" />}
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
      </RevealHeader>
      {search && info && !info.hasPostSearch && (
        <div className="muted small pad">
          {info.label} can't search all of its posts, so this searches the posts The Argonaut has already seen (followed,
          browsed and downloaded creators). To search everything a creator posted, use the search on their page.
        </div>
      )}
      {posts.isError && <div className="error">{String(posts.error)}</div>}
      {posts.isLoading && <div className="muted pad"><span className="spinner" /> Loading…</div>}
      {files ? <BrowseFilesGrid key={JSON.stringify([search, tagFilter, sort])} pages={posts.data?.pages ?? []}
        hasMore={!!posts.hasNextPage}
        fetchMore={async () => (await posts.fetchNextPage({ cancelRefetch: false, throwOnError: true })).data?.pages.length ?? 0} /> : (
      <div className="grid posts">
        {items.map((p) => (
          <PostCard key={`${p.service}:${p.creatorId}:${p.id}`} post={p} showCreator onDownload={(p) => dl.mutate(p)} />
        ))}
      </div>
      )}
      <InfiniteSentinel
        version={files ? posts.data?.pages.length : undefined}
        onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
        disabled={!posts.hasNextPage}
      />
    </div>
  );
}
