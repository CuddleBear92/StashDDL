import { useState } from "react";
import { useParams } from "react-router-dom";
import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, ref, uniquePages, type Post } from "../lib/api";
import { creatorPath, isSiteId, siteUrl, useSite } from "../lib/site";
import { formatDate, formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { FollowButton } from "../components/FollowButton";
import { notify } from "../components/Toasts";
import { usePostStates } from "./usePostStates";
import { refreshCreatorState, useCreatorMenu } from "../components/CreatorMenu";
import { useQueryClient } from "@tanstack/react-query";

export function CreatorPage() {
  const params = useParams();
  const site = isSiteId(params.site) ? params.site : "kemono";
  const service = params.service!;
  const creatorId = params.id!;
  const r = ref(site, service, creatorId);
  const info = useSite(site);
  const [q, setQ] = useState("");
  const [search, setSearch] = useState("");
  const [mediaType, setMediaType] = useState("");

  const qc = useQueryClient();
  const menu = useCreatorMenu();
  const blacklisted = useQuery({ queryKey: ["blacklisted", site, service, creatorId], queryFn: () => api.isBlacklisted(r) });
  const folder = useQuery({ queryKey: ["creatorFolder", site, service, creatorId], queryFn: () => api.creatorFolder(r) });
  const unblock = useMutation({
    mutationFn: () => api.blacklistRemove(r),
    onSuccess: () => {
      notify("Removed from the blacklist");
      refreshCreatorState(qc);
    },
  });
  const creator = useQuery({ queryKey: ["creator", site, service, creatorId], queryFn: () => api.creator(r) });
  const posts = useInfiniteQuery({
    queryKey: ["creatorPosts", site, service, creatorId, search, mediaType],
    queryFn: ({ pageParam }) =>
      api.creatorPosts(r, { offset: pageParam, q: search || undefined, mediaType: mediaType || undefined }),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
  });
  const items = uniquePages(posts.data?.pages, (p) => p.id);
  const states = usePostStates(items);

  const dlAll = useMutation({
    mutationFn: () => api.downloadCreator(r),
    onSuccess: () => notify("Queueing all posts. Watch Downloads for progress."),
    onError: (e) => notify(String(e), "err"),
  });
  const dlPost = useMutation({
    mutationFn: (p: Post) => api.downloadPost(r, p.id),
    onSuccess: (n) => notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"}` : "Nothing to download: everything is on disk or already in the queue"),
    onError: (e) => notify(String(e), "err"),
  });

  const c = creator.data;
  return (
    <div className="page">
      {blacklisted.data && (
        <div className="notice">
          This creator is blacklisted and hidden from search and feeds.
          <button className="btn small" onClick={() => unblock.mutate()}>
            Remove from blacklist
          </button>
        </div>
      )}
      <div
        className="creator-hero"
        onContextMenu={(e) => menu({ site, service, id: creatorId, name: c?.displayName || c?.name || creatorId }, e)}
      >
        <Thumb url={c?.bannerUrl} className="hero-banner" />
        <div className="hero-body">
          <Thumb
            url={c?.avatarUrl}
            thumbhash={c?.avatarThumbhash}
            className="avatar large"
            fallback={<span>{c?.name?.slice(0, 1).toUpperCase()}</span>}
          />
          <div className="hero-text">
            <h1>{c?.displayName || c?.name || creatorId}</h1>
            <div className="muted">
              <span className={`service svc-${service}`}>{service}</span>
              {c?.displayName && <> · @{c.name}</>}
              {c?.postCount != null && <> · {c.postCount} posts</>}
              {c && c.favorited > 0 && <> · ♥ {c.favorited}</>}
              {c && <> · updated {formatRelative(c.updated)}</>}
              {c?.indexed ? <> · indexed {formatDate(c.indexed)}</> : null}
            </div>
          </div>
          <div className="hero-actions">
            {!blacklisted.data && <FollowButton site={site} service={service} creatorId={creatorId} />}
            <button className="btn" onClick={() => dlAll.mutate()} disabled={dlAll.isPending}>
              ⤓ Download all
            </button>
            <button className="btn ghost" onClick={() => openUrl(siteUrl(info, creatorPath(site, service, creatorId)))}>
              Open on site ↗
            </button>
            {folder.data && (
              <button className="btn ghost" title={folder.data} onClick={() => api.openCreatorFolder(r)}>
                📂 Folder
              </button>
            )}
            <button
              className="btn ghost"
              title="More actions"
              onClick={(e) => menu({ site, service, id: creatorId, name: c?.displayName || c?.name || creatorId }, e)}
            >
              ⋯
            </button>
          </div>
        </div>
      </div>
      {creator.isError && <div className="error">{String(creator.error)}</div>}

      <div className="toolbar">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            setSearch(q.trim());
          }}
          className="row gap"
        >
          <input className="search" placeholder="Search this creator's posts…" value={q} onChange={(e) => setQ(e.target.value)} />
          <button className="btn">Search</button>
          {search && (
            <button
              type="button"
              className="btn ghost"
              onClick={() => {
                setQ("");
                setSearch("");
              }}
            >
              Clear
            </button>
          )}
        </form>
        {site === "cumst" && (
          <select value={mediaType} onChange={(e) => setMediaType(e.target.value)}>
            <option value="">All media</option>
            <option value="photos">Photos</option>
            <option value="videos">Videos</option>
            <option value="text">Text only</option>
          </select>
        )}
      </div>

      {posts.isError && <div className="error">{String(posts.error)}</div>}
      {posts.isLoading && <div className="muted pad"><span className="spinner" /> Loading posts…</div>}
      <div className="grid posts">
        {items.map((p) => (
          <PostCard key={p.id} post={p} state={states.get(p.id)} onDownload={(p) => dlPost.mutate(p)} />
        ))}
      </div>
      {!posts.isLoading && items.length === 0 && <div className="muted pad">No posts.</div>}
      <InfiniteSentinel
        onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
        disabled={!posts.hasNextPage}
      />
    </div>
  );
}
