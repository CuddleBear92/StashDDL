import { useState } from "react";
import { RevealHeader } from "../components/RevealHeader";
import { useUrlState } from "../lib/urlState";
import { useParams } from "react-router-dom";
import { CreatorHydrusPicker, CreatorHydrusTags } from "../components/HydrusPicker";
import { useInfiniteQuery, useMutation, useQueries, useQuery } from "@tanstack/react-query";
import { api, hasTag, isDm, isTextOnly, ref, uniquePages, type CreatorMediaFilter, type CreatorPostFiles, type FeedCursor, type JobEvent, type Post, type PostNav } from "../lib/api";
import { usePersistent } from "../lib/usePersistent";
import { creatorPath, isSiteId, SITE_LABELS, siteUrl, useSite } from "../lib/site";
import { ask } from "../lib/ask";
import { formatBytes, formatDate, formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { FollowButton } from "../components/FollowButton";
import { CreatorSites } from "../components/CreatorSites";
import { CreatorSocialLinks } from "../components/CreatorSocialLinks";
import { CreatorTagPicker } from "../components/CreatorTagPicker";
import { CreatorBooruTagsPanel } from "../components/BooruTags";
import { BooruFollowButton, BooruGallery, BooruLibraryCard, CreatorBooruCircles, MergedBooruGallery, useCreatorBoorus } from "../components/Boorus";
import { appPageLink, usePageLink } from "../lib/clipboard";
import { notify } from "../components/Toasts";
import { usePostStates } from "./usePostStates";
import { refreshCreatorState, useCreatorMenu } from "../components/CreatorMenu";
import { useQueryClient } from "@tanstack/react-query";
import { HideMenu } from "../components/HideMenu";
import { FileFilterPanel } from "../components/FileFilterPanel";
import { TagRulesPanel } from "../components/TagRulesPanel";
import { VersionsPanel, refreshVersions, ruleText } from "../components/VersionsPanel";
import { SkipMenu } from "../components/SkipMenu";
import { useTauriEvent } from "../lib/events";

export function CreatorPage() {
  const params = useParams();
  const site = isSiteId(params.site) ? params.site : "kemono";
  const service = params.service!;
  const creatorId = params.id!;
  const r = ref(site, service, creatorId);
  const info = useSite(site);
  usePageLink(appPageLink(site, service, creatorId), info ? siteUrl(info, creatorPath(site, service, creatorId)) : null);
  // Search and filters live in the URL, so going back here restores them.
  const [search, setSearch] = useUrlState("q");
  const [q, setQ] = useState(search);
  const [mediaType, setMediaType] = useUrlState("media");
  const [tag, setTag] = useUrlState("tag");

  const qc = useQueryClient();
  const menu = useCreatorMenu();
  const blacklisted = useQuery({ queryKey: ["blacklisted", site, service, creatorId], queryFn: () => api.isBlacklisted(r) });
  const unblock = useMutation({
    mutationFn: () => api.blacklistRemove(r),
    onSuccess: () => {
      notify("Removed from the blacklist");
      refreshCreatorState(qc);
    },
  });
  const creator = useQuery({ queryKey: ["creator", site, service, creatorId], queryFn: () => api.creator(r) });
  // The same person on other platforms (the sites' "Linked accounts").
  const accounts = useQuery({
    queryKey: ["linkedAccounts", service, creatorId, site],
    queryFn: () => api.linkedAccounts(r),
    staleTime: 3600_000,
  });
  const elsewhere = useQuery({
    queryKey: ["counterparts", site, service, creatorId],
    queryFn: () => api.creatorCounterparts(r),
    staleTime: 3600_000,
  });
  // The creator on the boorus that are on: a booru's circle opens its
  // posts in place of the sites' ("?booru=key").
  const [booruParam, setBooru] = useUrlState("booru");
  const cr = creator.data;
  const booruNames = [cr?.name, cr?.displayName, ...(accounts.data ?? []).map((a) => a.name)].filter(
    (n, i, all): n is string => !!n && all.indexOf(n) === i,
  );
  const boorus = useCreatorBoorus(service, creatorId, cr ? booruNames : []);
  const booruRow = boorus.rows.find((x) => x.booru === booruParam);
  const booruAll = booruParam === "all";
  const [showFilter, setShowFilter] = useState(false);
  const [showTags, setShowTags] = useState(false);
  const [showBooruTags, setShowBooruTags] = useState(false);
  const booruTags = useQuery({
    queryKey: ["creatorBlockedTags", service, creatorId],
    queryFn: () => api.creatorBlockedTags(service, creatorId),
  });
  const preferred = useQuery({ queryKey: ["preferredSite", site, service, creatorId], queryFn: () => api.preferredSite(r) });
  const tagLines = useQuery({ queryKey: ["tagLines", site, service, creatorId], queryFn: () => api.tagLines(r) });
  // The versions panel ("?versions=1" opens it, e.g. from a suggestion).
  const [versionsParam, setVersionsParam] = useUrlState("versions");
  const showVersions = versionsParam === "1";
  const versionRule = useQuery({ queryKey: ["versionRule", site, service, creatorId], queryFn: () => api.versionRule(r) });
  const approve = useMutation({
    mutationFn: () => api.setVersionRule(r, suggestion.data!.rule),
    onSuccess: (res) => {
      notify(`Only the best version is downloaded now${res.files ? `; ${res.files} queued lower-version download${res.files === 1 ? "" : "s"} removed` : ""}`);
      refreshVersions(qc);
    },
    onError: (e) => notify(String(e), "err"),
  });
  const dismiss = useMutation({
    mutationFn: () => api.dismissVersionSuggestion(r),
    onSuccess: () => refreshVersions(qc),
  });
  const savedFilter = useQuery({ queryKey: ["creatorFilter", site, service, creatorId], queryFn: () => api.creatorFilter(r) });
  const prefs = useQuery({ queryKey: ["creatorPrefs", site, service, creatorId], queryFn: () => api.creatorPrefs(r) });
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
  // The creator's copies on the other enabled sites: with more than one,
  // the posts of all of them are listed together (each post once, from
  // the first site in the sites' order), unless "only this site" is on.
  const copies = useQuery({
    queryKey: ["creatorCopies", site, service, creatorId, elsewhere.data?.length ?? 0],
    queryFn: () => api.creatorCopies(r),
    staleTime: 60_000,
  });
  const [onlyParam, setOnly] = useUrlState("only");
  const multi = (copies.data?.length ?? 0) > 1;
  const merged = multi && onlyParam !== "1" && !dms;
  const stats = useQuery({
    queryKey: ["creatorStats", site, service, creatorId, merged],
    queryFn: () => api.creatorStats(r, merged),
    enabled: copies.isFetched,
    staleTime: 60_000,
  });
  // All posts, "Downloaded" (this creator's posts with files on disk, from
  // the local library, newest post first) or "Not downloaded" (the site's
  // list minus posts with files on disk or on their way).
  const [dlParam, setDlParam] = useUrlState("downloaded");
  const downloadedOnly = dlParam === "1";
  const notDownloaded = dlParam === "0";
  const providerText = site === "cumst" && !merged && !downloadedOnly && mediaType === "text";
  const postQuery = { q: search || undefined, dms, tag: !dms && tag ? tag : undefined };
  const posts = useInfiniteQuery({
    queryKey: ["creatorPosts", site, service, creatorId, search, providerText, kind, tag],
    queryFn: ({ pageParam }) => api.creatorPosts(r, { offset: pageParam, ...postQuery, mediaType: providerText ? "text" : undefined }),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
    enabled: copies.isFetched && !merged,
  });
  const mergedPosts = useInfiniteQuery({
    queryKey: ["mergedCreatorPosts", site, service, creatorId, search, tag],
    queryFn: ({ pageParam }) => api.mergedCreatorPosts(r, postQuery, pageParam),
    initialPageParam: null as FeedCursor | null,
    getNextPageParam: (last) => last.cursor ?? undefined,
    enabled: merged,
  });
  const mergedErrors = merged ? [...new Set(mergedPosts.data?.pages.flatMap((p) => p.errors) ?? [])] : [];
  // Worked out in the background from the stored posts once the first
  // page is in (cached until they change): a rule that would skip lower
  // versions of posts, reusing rules saved for other creators.
  const suggestion = useQuery({
    queryKey: ["versionSuggestion", site, service, creatorId, posts.data?.pages.length ?? 0],
    queryFn: () => api.versionSuggestion(r),
    enabled: versionRule.isSuccess && !versionRule.data && !!posts.data,
    staleTime: 300_000,
    // Kept while more pages load (not from another creator).
    placeholderData: (prev, prevQuery) => (prevQuery?.queryKey[3] === creatorId && prevQuery?.queryKey[1] === site ? prev : undefined),
  });
  const libPosts = useInfiniteQuery({
    queryKey: ["creatorLibraryPosts", site, service, creatorId, merged],
    queryFn: ({ pageParam }) => api.creatorLibraryPosts(r, pageParam, 60, merged),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
    enabled: downloadedOnly,
  });
  const refreshFileFilters = () => {
    void qc.invalidateQueries({ queryKey: ["creatorPostFiles"] });
    if (downloadedOnly) void qc.invalidateQueries({ queryKey: ["creatorLibraryPosts"] });
  };
  useTauriEvent("download-status", refreshFileFilters);
  useTauriEvent("downloads-changed", refreshFileFilters);
  useTauriEvent<JobEvent>("job", (e) => {
    if (e.kind === "extract" && e.done) refreshFileFilters();
  });
  const libItems = libPosts.data?.pages.flatMap((p) => p.items) ?? [];
  // Booru downloads: shown as their file and booru post.
  const booruCards = new Map(libItems.filter((lp) => lp.booru).map((lp) => [lp.post.id, lp as typeof lp & { booru: NonNullable<typeof lp.booru> }]));
  const tags = useQuery({
    queryKey: ["creatorTags", site, service, creatorId],
    queryFn: () => api.creatorTags(r),
    enabled: !dms,
    staleTime: 3600_000,
  });
  const tagInfo = tags.data?.find((t) => t.tag === tag);
  // Some mirrors ignore tag queries. Verify the official source tags in
  // each returned page before deduplicating, without changing its cursor.
  const onlinePages = merged ? mergedPosts.data?.pages : posts.data?.pages;
  const matchingPages = tag && !dms ? onlinePages?.map((page) => ({
    items: page.items.filter((p) => hasTag(p, tagInfo ?? tag)),
  })) : onlinePages;
  const onlineItems: Post[] = uniquePages<Post>(matchingPages, (p) => p.id);
  // Which sites a listed post is on (merged list): the shown copy first.
  // A post met again on a later page (its dates differ by site) adds its
  // sites to the first listing.
  const sitesOf = new Map<string, Post["site"][]>();
  if (merged)
    for (const p of mergedPosts.data?.pages.flatMap((pg) => pg.items) ?? []) {
      const had = sitesOf.get(p.id) ?? [];
      for (const s of [p.site, ...p.alsoOn]) if (!had.includes(s)) had.push(s);
      sitesOf.set(p.id, had);
    }
  const { states: onlineStates, checked } = usePostStates(onlineItems);
  // Lower versions of posts (the creator's versions rule): dimmed with a
  // badge, or hidden.
  const [hideLower, setHideLower] = usePersistent("hideLowerVersions", false);
  const lowerIds = onlineItems.map((p) => p.id);
  const lower = useQuery({
    queryKey: ["lowerVersions", site, service, creatorId, lowerIds.length, versionRule.data],
    queryFn: () => api.lowerVersions(r, lowerIds),
    enabled: !!versionRule.data && lowerIds.length > 0,
    placeholderData: (prev, prevQuery) => (prevQuery?.queryKey[3] === creatorId && prevQuery?.queryKey[1] === site ? prev : undefined),
  });
  const lowerMap = new Map(versionRule.data ? (lower.data ?? []).map((l) => [l.postId, l]) : []);
  const [hideText, setHideText] = usePersistent("hideTextOnly", false);
  const localSearch = search.trim().toLowerCase();
  const shown = downloadedOnly
    ? libItems
        // Posts on disk only as lower-quality stand-ins are listed under
        // "Not downloaded" instead.
        .filter((lp) => lp.state?.state !== "lowq")
        .map((lp) => lp.post)
        .filter((p) => !info?.hasDms || isDm(p.id) === dms)
        // The site filters the online list; downloaded posts are filtered here.
        .filter((p) => dms || !tag || hasTag(p, tagInfo ?? tag))
        .filter((p) => !localSearch || [p.id, p.title, p.text, ...p.tags].some((s) => s.toLowerCase().includes(localSearch)))
    : onlineItems;
  // Each feed page gets its own local metadata query. Scrolling should
  // not ask the database to reclassify every earlier page.
  const fileFilterPages = !mediaType ? [] : downloadedOnly
    ? libPosts.data?.pages.map(({ items }) => items.map(({ post }) => post.id))
    : (merged ? mergedPosts : posts).data?.pages.map(({ items }) => items.map((p) => p.id));
  const fileTypes = useQueries({
    queries: (fileFilterPages ?? []).filter((ids) => ids.length > 0).map((ids, index) => {
      const postIds = [...new Set(ids)];
      return {
        queryKey: ["creatorPostFiles", site, service, creatorId, merged, index, postIds],
        queryFn: () => api.creatorPostFiles(r, postIds, merged),
        staleTime: 60_000,
      };
    }),
    combine: (results) => ({
      data: new Map<string, CreatorPostFiles>(results.flatMap(({ data }) => Object.entries(data ?? {}))),
      isFetching: results.some((r) => r.isFetching),
      error: results.find((r) => r.isError)?.error,
    }),
  });
  // Downloaded posts have files on disk by definition, so the filter only
  // applies to the online list.
  // "Not downloaded" also leaves out text-only posts (nothing to download),
  // and posts whose state is still being looked up.
  // A lower version that is on disk or queued anyway (downloaded before the
  // rule, or as a fallback) isn't skipped.
  const isSkippedLower = (p: Post) => {
    if (!lowerMap.has(p.id)) return false;
    const st = onlineStates.get(p.id);
    return !st || (st.done === 0 && st.queued === 0);
  };
  const hidingLower = hideLower && lowerMap.size > 0 && !downloadedOnly;
  const listed = notDownloaded
    ? shown.slice(0, checked).filter((p) => {
        const st = onlineStates.get(p.id);
        // Lower-quality stand-ins only: the originals are still missing.
        return !isTextOnly(p) && (!st || st.state === "lowq" || (st.done === 0 && st.queued === 0));
      })
    : hideText && !downloadedOnly && mediaType !== "text"
      ? shown.filter((p) => !isTextOnly(p))
      : shown;
  const eligible = hidingLower ? listed.filter((p) => !isSkippedLower(p)) : listed;
  let unresolved = 0;
  const items = !mediaType ? eligible : eligible.filter((p) => {
    const m = fileTypes.data.get(p.id);
    if (m?.kinds.includes(mediaType as CreatorMediaFilter)) return true;
    // The provider explicitly identified these as text-only; don't require
    // a full detail record for each one. A known saved attachment still wins.
    if (mediaType === "text" && !downloadedOnly && providerText && m && !m.kinds.length && isTextOnly(p)) return true;
    if (mediaType !== "extracted" && m?.incomplete) unresolved += 1;
    return false;
  });
  const states = downloadedOnly
    ? new Map(libItems.filter((lp) => lp.state).map((lp) => [lp.post.id, lp.state!]))
    : onlineStates;
  const active = downloadedOnly ? libPosts : merged ? mergedPosts : posts;
  const waitingForTypes = !!mediaType && fileTypes.isFetching;
  const filterFailed = !!mediaType && !!fileTypes.error;
  // Opened posts move through this same list when it's filtered; with only
  // "Hide text-only" on, through the site's order minus text-only posts.
  const filtered = !!search || !!mediaType || !!tag || downloadedOnly || notDownloaded || dms || hidingLower;
  // A merged list moves through its own posts (the same post id on every
  // site); one site's list of a creator on several opens that site's copy.
  const postNav: PostNav | undefined = merged
    ? { ids: items.map((p) => p.id) }
    : filtered
    ? { ids: items.map((p) => p.id), only: multi || undefined }
    : hideText
      ? { skipText: true, only: multi || undefined }
      : multi
        ? { only: true }
        : undefined;

  const dlAll = useMutation({
    mutationFn: async () => {
      // Every copy: a post already downloaded (or queued) through one site
      // isn't fetched again through another, so the others fill the gaps.
      const list = merged ? copies.data! : [[site, creatorId] as const];
      for (const [s, id] of list) await api.downloadCreator(ref(s, service, id));
    },
    onSuccess: () => notify("Queueing all posts. Watch Downloads for progress."),
    onError: (e) => notify(String(e), "err"),
  });
  const forceRefresh = useMutation({
    mutationFn: async () => {
      const scope = merged ? copies.data!.map(([s]) => SITE_LABELS[s]).join(", ") : SITE_LABELS[site];
      if (!(await ask(`Force refresh all posts for ${cr?.displayName || cr?.name || creatorId} on ${scope}?\n\nThe app will read the complete post list and then request each individual post again (including DMs where supported), even if already cached. This can take a long time. The normal site rate limits still apply. You can keep using the app; progress is shown in background jobs.`))) return;
      await api.forceRefreshCreatorPosts(r, merged);
    },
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
      {/* Keep the 180 px banner and its top border above the compact header. */}
      <RevealHeader hideTop={181}>
      <div
        className="creator-hero"
        onContextMenu={(e) => menu({ site, service, id: creatorId, name: c?.displayName || c?.name || creatorId }, e)}
      >
        <Thumb url={c?.bannerUrl} className="hero-banner" />
        <div className="hero-body">
          <div className="hero-avatar">
            <Thumb
              url={c?.avatarUrl}
              thumbhash={c?.avatarThumbhash}
              className="avatar large"
              fallback={<span>{c?.name?.slice(0, 1).toUpperCase()}</span>}
            />
            {!blacklisted.data && <FollowButton site={site} service={service} creatorId={creatorId} merged={merged} countReady={copies.isFetched} />}
            {!blacklisted.data && cr && boorus.rows.some((b) => b.search) && (
              <BooruFollowButton site={site} service={service} creatorId={creatorId} creatorName={c?.displayName || c?.name || creatorId} />
            )}
          </div>
          <div className="hero-text">
            <div className="hero-title">
              <h1>{c?.displayName || c?.name || creatorId}</h1>
              <CreatorSites
                current={c}
                others={elsewhere.data ?? []}
                merged={onlyParam !== "1" && !dms}
                hasCopies={multi}
                onMerged={(on) => setOnly(on ? "" : "1")}
                accounts={accounts.data}
                away={!!booruRow || booruAll}
                onBack={() => setBooru("")}
              />
            </div>
            <div className="muted">
              <span className={`service svc-${service}`}>{service}</span>
              {c?.displayName && <> · @{c.name}</>}
              {c?.postCount != null && <> · {c.postCount} posts</>}
              {c && c.favorited > 0 && <> · ♥ {c.favorited}</>}
              {c && <> · updated {formatRelative(c.updated)}</>}
              {c?.indexed ? <> · indexed {formatDate(c.indexed)}</> : null}
              {stats.data && stats.data.sizedFiles > 0 && (
                <span
                  title={
                    stats.data.sizedFiles < stats.data.totalFiles
                      ? `Sizes known for ${stats.data.sizedFiles.toLocaleString()} of ${stats.data.totalFiles.toLocaleString()} files in ${stats.data.postsKnown.toLocaleString()} known posts`
                      : `All ${stats.data.totalFiles.toLocaleString()} files in ${stats.data.postsKnown.toLocaleString()} known posts`
                  }
                >
                  {" "}
                  · {stats.data.sizedFiles < stats.data.totalFiles ? "at least " : ""}
                  {formatBytes(stats.data.totalBytes)} of files
                </span>
              )}
            </div>
            <CreatorSocialLinks service={service} creatorId={creatorId} />
            {suggestion.data && !versionRule.data && !showVersions && (
              <div className="suggestion-pill" title={suggestion.data.examples[0]?.titles.map(([t, r]) => `${r === 0 ? "✓" : "✕"} ${t}`).join("\n")}>
                <span>
                  💡 Suggested: download only the best version ({ruleText(suggestion.data.rule)}), skipping{" "}
                  {suggestion.data.skips} lower version{suggestion.data.skips === 1 ? "" : "s"}
                </span>
                <button className="btn small primary" disabled={approve.isPending} onClick={() => approve.mutate()}>
                  Approve
                </button>
                <button className="btn small" onClick={() => setVersionsParam("1")}>
                  Review…
                </button>
                <button className="icon-btn small" title="Don't suggest this again" onClick={() => dismiss.mutate()}>
                  ✕
                </button>
              </div>
            )}
          </div>
          <div className="hero-actions">
            <button className="btn" onClick={() => dlAll.mutate()} disabled={dlAll.isPending}>
              ⤓ Download all
            </button>
            {!booruAll && !booruRow && (
              <button className="btn" onClick={() => forceRefresh.mutate()} disabled={!copies.isSuccess || forceRefresh.isPending}
                title="Read the complete list and refresh every post's detail on the selected mirror(s)">
                ↻ Force refresh all posts…
              </button>
            )}
            <SkipMenu
              builtIn={(prefs.data?.skipPreviewGifs ? 1 : 0) + (prefs.data?.skipRedgifsCopies ? 1 : 0)}
              filter={savedFilter.data?.length ? savedFilter.data.map((x) => `${x.keep ? "keep" : "skip"} ${x.text}`).join(", ") : null}
              filterOpen={showFilter}
              onFilter={() => setShowFilter(!showFilter)}
              versions={versionRule.data ? ruleText(versionRule.data) : null}
              versionsOpen={showVersions}
              onVersions={() => setVersionsParam(showVersions ? "" : "1")}
              tags={
                tagLines.data?.length
                  ? `${tagLines.data.length} line${tagLines.data.length === 1 ? "" : "s"}: ${tagLines.data
                      .slice(0, 3)
                      .map((x) => x.text)
                      .join(", ")}${tagLines.data.length > 3 ? ", …" : ""}`
                  : null
              }
              tagsOpen={showTags}
              onTags={() => setShowTags(!showTags)}
              booruTags={booruTags.data?.length ? booruTags.data.join(" ") : null}
              booruTagsOpen={showBooruTags}
              onBooruTags={() => setShowBooruTags(!showBooruTags)}
              sites={(copies.data ?? []).map(([s]) => s)}
              preferred={preferred.data ?? null}
              onPreferred={async (p) => {
                await api.setPreferredSite(r, p);
                for (const k of ["preferredSite", "creatorCopies", "mergedPost", "mergedCreatorPosts", "post"]) qc.invalidateQueries({ queryKey: [k] });
              }}
            />
            <button
              className="btn ghost"
              title="More actions: open on site, copy link, open folder…"
              onClick={(e) => menu({ site, service, id: creatorId, name: c?.displayName || c?.name || creatorId, copyLink: true }, e)}
            >
              ⋯
            </button>
          </div>
          <div className="hero-secondary">
            <div className="creator-sites hero-boorus">
              <CreatorBooruCircles rows={boorus.rows} open={booruRow ? booruRow.booru : booruAll ? "all" : null} checking={boorus.checking} onOpen={setBooru} />
            </div>
            <div className="hero-hydrus">
              <CreatorHydrusPicker site={site} service={service} creatorId={creatorId} />
              <CreatorHydrusTags site={site} service={service} creatorId={creatorId} />
            </div>
          </div>
        </div>
      </div>
      {!booruAll && !booruRow && (
      <>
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
          <span className="search-wrap">
            <input
              className={`search${q ? " has-value" : ""}${search ? " active-filter" : ""}`}
              placeholder={dms ? "🔍 Search DMs…" : "🔍 Search posts…"}
              title="Press Enter to search"
              value={q}
              onChange={(e) => setQ(e.target.value)}
            />
            {(q || search) && (
              <button
                type="button"
                className="icon-btn search-clear"
                title="Clear the search"
                onClick={() => {
                  setQ("");
                  setSearch("");
                }}
              >
                ✕
              </button>
            )}
          </span>
        </form>
        {!dms && (tags.data?.length || tag) ? (
          <CreatorTagPicker key={`${site}:${service}:${creatorId}`} tags={tags.data ?? []} value={tag} onChange={setTag} />
        ) : null}
        <select aria-label="File type" className={mediaType ? "active-filter" : ""} value={mediaType} onChange={(e) => setMediaType(e.target.value)}>
          <option value="">All files</option>
          <option value="photos">Images</option>
          <option value="gifs">GIFs</option>
          <option value="videos">Videos</option>
          <option value="archives">Archives</option>
          <option value="extracted">Extracted archives</option>
          <option value="other">Other files</option>
          <option value="text">Text only</option>
        </select>
        <div
          className="segmented"
          role="group"
          title="Filter by what's on disk. Posts that only have lower-quality stand-ins (the original failed) count as not downloaded."
        >
          {(
            [
              ["", "All"],
              ["1", "Downloaded"],
              ["0", "Not downloaded"],
            ] as const
          ).map(([v, label]) => (
            <button key={v} className={dlParam === v ? "on" : ""} onClick={() => setDlParam(v)}>
              {label}
            </button>
          ))}
        </div>
        <HideMenu
          options={[
            ...(!dlParam
              ? [{ label: "Text-only", hint: "Posts without any images, videos or files", checked: hideText, onChange: setHideText }]
              : []),
            ...(versionRule.data && !downloadedOnly
              ? [
                  {
                    label: `Lower versions${lowerMap.size ? ` (${[...lowerMap.keys()].filter((id) => isSkippedLower({ id } as Post)).length})` : ""}`,
                    hint: `Not downloaded because a better version is (${ruleText(versionRule.data)})`,
                    checked: hideLower,
                    onChange: setHideLower,
                  },
                ]
              : []),
          ]}
        />
      </div>
      </>
      )}
      </RevealHeader>
      {creator.isError && <div className="error">{String(creator.error)}</div>}

      {showBooruTags && (
        <CreatorBooruTagsPanel service={service} creatorId={creatorId} onClose={() => setShowBooruTags(false)} />
      )}
      {booruAll ? (
        <MergedBooruGallery site={site} service={service} creatorId={creatorId} creatorName={c?.name || creatorId} rows={boorus.rows} />
      ) : booruRow ? (
        <BooruGallery
          key={booruRow.booru}
          site={site}
          service={service}
          creatorId={creatorId}
          creatorName={c?.name || creatorId}
          row={booruRow}
          names={booruNames}
        />
      ) : (
      <>
      {showFilter && <FileFilterPanel site={site} service={service} creatorId={creatorId} onClose={() => setShowFilter(false)} />}
      {showTags && <TagRulesPanel site={site} service={service} creatorId={creatorId} onClose={() => setShowTags(false)} />}
      {showVersions && (
        <VersionsPanel
          site={site}
          service={service}
          creatorId={creatorId}
          initial={suggestion.data?.rule}
          onClose={() => setVersionsParam("")}
        />
      )}
      {active.isError && <div className="error">{String(active.error)}</div>}
      {merged && (
        <div className="muted small pad-s merged-note">
          Posts from all {copies.data!.length} sites this creator is on, each post once (from the first site in
          Settings' order that has it).{" "}
          <button className="link-btn" onClick={() => setOnly("1")}>
            Show only {info?.label ?? site}
          </button>
          {mergedErrors.length > 0 && <span className="err-text"> · Not reached: {mergedErrors.join("; ")}</span>}
        </div>
      )}
      {active.isLoading && <div className="muted pad"><span className="spinner" /> Loading posts…</div>}
      {downloadedOnly && libPosts.data && (
        <div className="muted small pad-s">{(libPosts.data.pages[0]?.total ?? 0).toLocaleString()} posts with files on disk</div>
      )}
      <div className="grid posts">
        {items.map((p) => {
          const bc = downloadedOnly ? booruCards.get(p.id) : undefined;
          return bc ? <BooruLibraryCard key={p.id} lp={bc} /> : (
          <PostCard
            key={p.id}
            post={p}
            state={states.get(p.id)}
            onDownload={(p) => dlPost.mutate(p)}
            postNav={postNav}
            sites={merged ? sitesOf.get(p.id) : undefined}
            lower={!downloadedOnly && isSkippedLower(p) ? lowerMap.get(p.id) : undefined}
          />
          );
        })}
      </div>
      {unresolved > 0 && <div className="muted small pad-s">
        Attachment types could not be confirmed for {unresolved.toLocaleString()} loaded {unresolved === 1 ? "post" : "posts"}.
      </div>}
      {filterFailed && <div className="error">Couldn’t read attachment types: {String(fileTypes.error)}</div>}
      {!active.isLoading && items.length === 0 && (
        <div className="muted pad">
          {mediaType
            ? (waitingForTypes || (active.hasNextPage && !filterFailed) ? "Looking for matching posts…" : "No confirmed matches for this file type.")
            : downloadedOnly
            ? "Nothing from this creator is downloaded yet."
            : notDownloaded && !active.hasNextPage
              ? "Everything here is downloaded."
              : notDownloaded
                ? "Looking for posts that aren't downloaded…"
                : tag && active.hasNextPage ? "Looking for posts with this tag…" : tag ? "No posts with this tag." : "No posts."}
        </div>
      )}
      <InfiniteSentinel
        onVisible={() => active.hasNextPage && !active.isFetchingNextPage && active.fetchNextPage()}
        disabled={!active.hasNextPage || waitingForTypes || filterFailed || (!!tag && !dms && tags.isLoading)}
        // A page that adds nothing visible (filtered out) looks again, so
        // the list keeps filling while the end of it is on screen.
        version={active.data?.pages.length}
      />
      </>
      )}
    </div>
  );
}
