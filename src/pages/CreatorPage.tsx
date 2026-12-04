import { useState } from "react";
import { useUrlState } from "../lib/urlState";
import { useBackspace } from "../lib/useBackspace";
import { useGoUp } from "../lib/nav";
import { Link, useParams } from "react-router-dom";
import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, hasTag, isDm, isTextOnly, ref, uniquePages, type CreatorPrefs, type Post, type PostNav } from "../lib/api";
import { usePersistent } from "../lib/usePersistent";
import { creatorPath, isSiteId, siteUrl, useSite, useSites } from "../lib/site";
import { formatDate, formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { FollowButton } from "../components/FollowButton";
import { notify } from "../components/Toasts";
import { usePostStates } from "./usePostStates";
import { refreshCreatorState, useCreatorMenu } from "../components/CreatorMenu";
import { useQueryClient } from "@tanstack/react-query";
import { Switch } from "../components/Switch";
import { FileFilterPanel } from "../components/FileFilterPanel";
import { useTauriEvent } from "../lib/events";

export function CreatorPage() {
  const params = useParams();
  const site = isSiteId(params.site) ? params.site : "kemono";
  const service = params.service!;
  const creatorId = params.id!;
  const r = ref(site, service, creatorId);
  const info = useSite(site);
  // Backspace goes back to the creator list (with its search kept).
  const goUp = useGoUp();
  useBackspace(() => goUp(`/browse/${site}`));
  // Search and filters live in the URL, so going back here restores them.
  const [search, setSearch] = useUrlState("q");
  const [q, setQ] = useState(search);
  const [mediaType, setMediaType] = useUrlState("media");
  const [tag, setTag] = useUrlState("tag");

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
  const sites = useSites();
  const siteLabel = (id: string) => sites.data?.find((x) => x.id === id)?.label ?? id;
  const elsewhere = useQuery({
    queryKey: ["counterparts", site, service, creatorId],
    queryFn: () => api.creatorCounterparts(r),
    staleTime: 3600_000,
  });
  const [showFilter, setShowFilter] = useState(false);
  const savedFilter = useQuery({ queryKey: ["creatorFilter", site, service, creatorId], queryFn: () => api.creatorFilter(r) });
  const prefs = useQuery({ queryKey: ["creatorPrefs", site, service, creatorId], queryFn: () => api.creatorPrefs(r) });
  const setPrefs = useMutation({
    mutationFn: (p: Partial<CreatorPrefs>) =>
      api.setCreatorPrefs(r, { skipPreviewGifs: false, skipRedgifsCopies: false, ...prefs.data, ...p }),
    onSuccess: () => {
      for (const key of ["creatorPrefs", "post", "postStates", "libraryPosts", "creatorLibraryPosts", "libraryCreators", "subscriptionStats"]) {
        qc.invalidateQueries({ queryKey: [key] });
      }
    },
    onError: (e) => notify(String(e), "err"),
  });
  // Posts or DMs (sites that publish DMs, e.g. cum.st).
  const [kindParam, setKind] = useUrlState("kind", "posts");
  const kind: "posts" | "dms" = kindParam === "dms" ? "dms" : "posts";
  const dms = kind === "dms";
  const dmCount = useQuery({
    queryKey: ["creatorDmCount", site, service, creatorId],
    queryFn: async () => (await api.creatorPosts(r, { dms: true })).total,
    enabled: !!info?.hasDms,
    staleTime: 300_000,
  });
  const posts = useInfiniteQuery({
    queryKey: ["creatorPosts", site, service, creatorId, search, mediaType, kind, tag],
    queryFn: ({ pageParam }) =>
      api.creatorPosts(r, { offset: pageParam, q: search || undefined, mediaType: mediaType || undefined, dms, tag: tag || undefined }),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
  });
  // "Downloaded only": this creator's posts with files on disk, from the
  // local library (complete list, newest post first).
  const [dlParam, setDlParam] = useUrlState("downloaded");
  const downloadedOnly = dlParam === "1";
  const setDownloadedOnly = (v: boolean) => setDlParam(v ? "1" : "");
  const libPosts = useInfiniteQuery({
    queryKey: ["creatorLibraryPosts", site, service, creatorId],
    queryFn: ({ pageParam }) => api.creatorLibraryPosts(r, pageParam),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
    enabled: downloadedOnly,
  });
  useTauriEvent("download-status", () => downloadedOnly && qc.invalidateQueries({ queryKey: ["creatorLibraryPosts"] }));
  const libItems = libPosts.data?.pages.flatMap((p) => p.items) ?? [];
  const onlineItems = uniquePages(posts.data?.pages, (p) => p.id);
  const onlineStates = usePostStates(onlineItems);
  const [hideText, setHideText] = usePersistent("hideTextOnly", false);
  const tags = useQuery({
    queryKey: ["creatorTags", site, service, creatorId],
    queryFn: () => api.creatorTags(r),
    enabled: !dms,
    staleTime: 3600_000,
  });
  const tagInfo = tags.data?.find((t) => t.tag === tag);
  const shown = downloadedOnly
    ? libItems
        .map((lp) => lp.post)
        .filter((p) => !info?.hasDms || isDm(p.id) === dms)
        // The site filters the online list; downloaded posts are filtered here.
        .filter((p) => !tag || hasTag(p, tagInfo ?? tag))
    : onlineItems;
  // Downloaded posts have files on disk by definition, so the filter only
  // applies to the online list.
  const items = hideText && !downloadedOnly ? shown.filter((p) => !isTextOnly(p)) : shown;
  const states = downloadedOnly
    ? new Map(libItems.filter((lp) => lp.state).map((lp) => [lp.post.id, lp.state!]))
    : onlineStates;
  const active = downloadedOnly ? libPosts : posts;
  // Opened posts move through this same list when it's filtered; with only
  // "Hide text-only" on, through the site's order minus text-only posts.
  const filtered = !!search || !!mediaType || !!tag || downloadedOnly || dms;
  const postNav: PostNav | undefined = filtered
    ? { ids: items.map((p) => p.id) }
    : hideText
      ? { skipText: true }
      : undefined;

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
            {!!elsewhere.data?.length && (
              <div className="muted small also-on">
                Also on:{" "}
                {elsewhere.data.map((o, i) => (
                  <span key={o.site}>
                    {i > 0 && " · "}
                    <Link className="link" to={`/c/${o.site}/${o.service}/${encodeURIComponent(o.id)}`} title={`${o.displayName || o.name} on ${siteLabel(o.site)}`}>
                      {siteLabel(o.site)}
                    </Link>
                  </span>
                ))}
              </div>
            )}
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

      {info?.hasDms && (
        <div className="tabs">
          <button className={!dms ? "active" : ""} onClick={() => setKind("posts")}>
            Posts{c?.postCount != null ? ` (${c.postCount.toLocaleString()})` : ""}
          </button>
          <button className={dms ? "active" : ""} onClick={() => setKind("dms")}>
            DMs{dmCount.data != null ? ` (${dmCount.data.toLocaleString()})` : ""}
          </button>
        </div>
      )}
      <div className="toolbar">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            setSearch(q.trim());
          }}
          className="row gap"
        >
          <input className="search" placeholder={dms ? "Search this creator's DMs…" : "Search this creator's posts…"} value={q} onChange={(e) => setQ(e.target.value)} />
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
        {!dms && (tags.data?.length || tag) ? (
          <select
            className={tag ? "active-filter" : ""}
            value={tag}
            onChange={(e) => setTag(e.target.value)}
            title="Only posts with this tag (the creator's own tags)"
          >
            <option value="">All tags</option>
            {tag && !tagInfo && <option value={tag}>{tag}</option>}
            {tags.data?.map((t) => (
              <option key={t.tag} value={t.tag}>
                {t.label} ({t.count})
              </option>
            ))}
          </select>
        ) : null}
        <Switch checked={hideText} onChange={setHideText} label="Hide text-only" title="Hide posts without any images, videos or files" />
        <button
          className={`btn${savedFilter.data ? " active-filter" : ""}`}
          onClick={() => setShowFilter(!showFilter)}
          title={savedFilter.data ? `File filter: ${savedFilter.data}` : "Skip files of this creator by their name (regular expression)"}
        >
          {savedFilter.data ? "File filter ✓" : "File filter"}
        </button>
        <Switch
          checked={prefs.data?.skipPreviewGifs ?? false}
          onChange={(v) => setPrefs.mutate({ skipPreviewGifs: v })}
          label="Skip preview GIFs"
          title="For this creator only: don't download GIFs uploaded to the site when the post also has a video (low-res previews of it)"
        />
        <Switch
          checked={prefs.data?.skipRedgifsCopies ?? false}
          onChange={(v) => setPrefs.mutate({ skipRedgifsCopies: v })}
          label="Skip RedGifs copies"
          title="For this creator only: don't download RedGifs videos when the post also has the video elsewhere (MEGA, Drive, the site). If that other copy fails to download, the RedGifs copy is downloaded instead."
        />
        <Switch
          checked={downloadedOnly}
          onChange={setDownloadedOnly}
          label="Downloaded only"
          title="Show only posts with files on disk (complete, partial or lower quality)"
        />
        {site === "cumst" && !downloadedOnly && (
          <select value={mediaType} onChange={(e) => setMediaType(e.target.value)}>
            <option value="">All media</option>
            <option value="photos">Photos</option>
            <option value="videos">Videos</option>
            <option value="text">Text only</option>
          </select>
        )}
      </div>

      {showFilter && <FileFilterPanel site={site} service={service} creatorId={creatorId} />}
      {active.isError && <div className="error">{String(active.error)}</div>}
      {active.isLoading && <div className="muted pad"><span className="spinner" /> Loading posts…</div>}
      {downloadedOnly && libPosts.data && (
        <div className="muted small pad-s">{(libPosts.data.pages[0]?.total ?? 0).toLocaleString()} posts with files on disk</div>
      )}
      <div className="grid posts">
        {items.map((p) => (
          <PostCard key={p.id} post={p} state={states.get(p.id)} onDownload={(p) => dlPost.mutate(p)} postNav={postNav} />
        ))}
      </div>
      {!active.isLoading && items.length === 0 && (
        <div className="muted pad">{downloadedOnly ? "Nothing from this creator is downloaded yet." : "No posts."}</div>
      )}
      <InfiniteSentinel
        onVisible={() => active.hasNextPage && !active.isFetchingNextPage && active.fetchNextPage()}
        disabled={!active.hasNextPage}
      />
    </div>
  );
}
