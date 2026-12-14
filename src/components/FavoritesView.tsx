import { useMemo, useState } from "react";
import { ask } from "../lib/ask";
import { Link, useNavigate } from "react-router-dom";
import { useLinkState } from "../lib/nav";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type CrossImport, type FavoriteCreator, type Post, type SiteId } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatRelative } from "../lib/media";
import { useSites } from "../lib/site";
import { usePersistent } from "../lib/usePersistent";
import { useUrlState } from "../lib/urlState";
import { Thumb } from "./Thumb";
import { PostCard } from "./PostCard";
import { notify } from "./Toasts";
import { useCreatorMenu } from "./CreatorMenu";
import { SourceIcon } from "./SourceIcon";

/**
 * Favorites/bookmarks from the logged-in accounts on every site, in one list.
 * The same creator favorited on several sites (or matched there by the
 * platform's own ID) is one entry; creators followed on any of their sites
 * drop out of the list. Posts show their download state.
 */
export function FavoritesView() {
  const linkState = useLinkState();
  const qc = useQueryClient();
  const sites = useSites();
  const menu = useCreatorMenu();
  const nav = useNavigate();
  // Tab and filter live in the URL, so coming back to the list (from a
  // creator page) finds it as it was left, scrolled to the same place.
  const [tabParam, setTabParam] = useUrlState("favtab", "creators");
  const tab = tabParam === "posts" ? "posts" : "creators";
  const setTab = (t: "creators" | "posts") => setTabParam(t);
  const [backfill, setBackfill] = useState(false);
  const status = useQuery({ queryKey: ["favoritesStatus"], queryFn: api.favoritesStatus });
  const creators = useQuery({ queryKey: ["favoriteCreators"], queryFn: () => api.favoriteCreators(false) });
  const posts = useQuery({ queryKey: ["favoritePosts"], queryFn: api.favoritePosts, enabled: tab === "posts" });
  const refresh = () => {
    for (const k of ["favoritesStatus", "favoriteCreators", "favoritePosts", "managedCreators", "subscriptions"]) {
      qc.invalidateQueries({ queryKey: [k] });
    }
  };
  useTauriEvent("favorites-changed", refresh);
  useTauriEvent("subscriptions-changed", refresh);
  useTauriEvent("download-status", () => qc.invalidateQueries({ queryKey: ["favoritePosts"] }));

  const act = useMutation({
    mutationFn: (f: () => Promise<unknown>) => f(),
    onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });
  // Every favorite, followed or not, for following them on other sites.
  const everyFav = useQuery({ queryKey: ["favoriteCreators", "all"], queryFn: () => api.favoriteCreators(true) });
  const pairs = useMemo(() => {
    const out: { from: SiteId; to: SiteId; count: number; services: string[] }[] = [];
    const enabled = (sites.data ?? []).filter((x) => x.enabled);
    // Every site's favorite, from the merged entries.
    const perSite = (everyFav.data ?? []).flatMap((f) =>
      (f.sites?.length ? f.sites.filter((m) => m.favorited) : [{ site: f.creator.site }]).map((m) => ({ site: m.site, service: f.creator.service })),
    );
    for (const a of enabled) {
      const mine = perSite.filter((f) => f.site === a.id).map((f) => ({ creator: f }));
      for (const b of enabled) {
        if (b.id === a.id) continue;
        const shared = mine.filter((f) => b.services.includes(f.creator.service));
        if (shared.length) {
          out.push({ from: a.id, to: b.id, count: shared.length, services: [...new Set(shared.map((f) => f.creator.service))] });
        }
      }
    }
    return out;
  }, [sites.data, everyFav.data]);
  const [crossResult, setCrossResult] = useState<{ from: SiteId; to: SiteId; r: CrossImport } | null>(null);
  const cross = useMutation({
    mutationFn: async (p: { from: SiteId; to: SiteId }) => ({ ...p, r: await api.crossFollowFavorites(p.from, p.to, backfill) }),
    onSuccess: (res) => setCrossResult(res),
    onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });

  const reload = useMutation({
    mutationFn: () => api.refreshFavorites(),
    onSettled: refresh,
  });

  const label = (id: string) => sites.data?.find((s) => s.id === id)?.label ?? id;
  const st = status.data ?? [];
  const loggedIn = st.filter((s) => s.loggedIn);
  // Filter and order of the favorite creators (kept between visits).
  const [favQ, setFavQ] = useUrlState("favq");
  const [favSort, setFavSort] = usePersistent("favoritesSort", "updated");
  const favCreators = useMemo(() => {
    const words = favQ.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const list = (creators.data ?? []).filter((f) => {
      if (!words.length) return true;
      const c = f.creator;
      const hay = `${c.displayName ?? ""} ${c.name} ${c.id} ${c.service}`.toLowerCase();
      return words.every((w) => hay.includes(w));
    });
    const name = (f: FavoriteCreator) => (f.creator.displayName || f.creator.name).toLowerCase();
    const by: Record<string, (a: FavoriteCreator, b: FavoriteCreator) => number> = {
      updated: (a, b) => b.creator.updated - a.creator.updated,
      favorited: (a, b) => b.favoritedAt - a.favoritedAt || a.position - b.position,
      name: (a, b) => name(a).localeCompare(name(b)),
      popular: (a, b) => b.creator.favorited - a.creator.favorited,
      posts: (a, b) => (b.creator.postCount ?? -1) - (a.creator.postCount ?? -1),
    };
    // "site": the sites' own order, as read.
    if (favSort === "site") return list;
    const cmp = by[favSort] ?? by.updated;
    return [...list].sort((a, b) => cmp(a, b) || name(a).localeCompare(name(b)));
  }, [creators.data, favQ, favSort]);
  const unfollowedCount = creators.data?.length ?? 0;
  // The same post favorited on several sites shows once (its most
  // downloaded copy).
  const favPosts = useMemo(() => {
    const rank = (s?: string) => (s === "complete" ? 2 : s === "partial" ? 1 : 0);
    const best = new Map<string, NonNullable<typeof posts.data>[number]>();
    for (const lp of posts.data ?? []) {
      const k = `${lp.post.service}:${lp.post.id}`;
      const had = best.get(k);
      if (!had || rank(lp.state?.state) > rank(had.state?.state)) best.set(k, lp);
    }
    return [...best.values()];
  }, [posts.data]);

  const follow = (f: FavoriteCreator, all: boolean) =>
    act.mutate(async () => {
      await api.subscribe(ref(f.creator.site, f.creator.service, f.creator.id), all);
      notify(all ? `Following ${f.creator.name}; existing posts are being queued.` : `Following ${f.creator.name}.`);
    });

  return (
    <div className="stack">
      <div className="card favorites-head">
        <div className="row between wrap gap">
          <div className="small">
            {loggedIn.length === 0 ? (
              <span>
                Log in on the <Link className="link" to="/settings#accounts">Settings → Accounts</Link> to read your favorites and bookmarks from each site.
              </span>
            ) : (
              st.map((s) => (
                <div key={s.site}>
                  <b>{label(s.site)}</b>:{" "}
                  {!s.loggedIn ? (
                    <span className="muted">not logged in</span>
                  ) : (
                    <>
                      {s.creators} creators, {s.posts} posts · read {formatRelative(s.refreshedAt)}
                      {s.site === "cumst" && <span className="muted"> (experimental)</span>}
                      {s.error && <span className="err"> · {s.error}</span>}
                    </>
                  )}
                </div>
              ))
            )}
          </div>
          <button className="btn" onClick={() => reload.mutate()} disabled={reload.isPending || loggedIn.length === 0}>
            {reload.isPending ? (
              <>
                <span className="spinner" /> Reading favorites…
              </>
            ) : (
              "⟳ Refresh favorites"
            )}
          </button>
        </div>
      </div>

      <div className="tabs">
        <button className={tab === "creators" ? "active" : ""} onClick={() => setTab("creators")}>
          Favorite creators ({unfollowedCount} not followed)
        </button>
        <button className={tab === "posts" ? "active" : ""} onClick={() => setTab("posts")}>
          Favorite posts{posts.data ? ` (${favPosts.length})` : ""}
        </button>
      </div>

      {tab === "creators" && (
        <>
          <div className="row gap wrap">
            <button
              className="btn primary"
              disabled={unfollowedCount === 0 || act.isPending}
              onClick={async () =>
                await ask(
                  `Follow all ${unfollowedCount} favorite creators${backfill ? " and download everything they've posted" : ""}?`,
                ) &&
                act.mutate(async () => {
                  const n = await api.followAllFavorites(backfill);
                  notify(`Now following ${n} more creators.`);
                })
              }
            >
              + Follow all
            </button>
            <label className="check small">
              <input type="checkbox" checked={backfill} onChange={(e) => setBackfill(e.target.checked)} />
              also download their existing posts (can be very large)
            </label>
          </div>
          {pairs.length > 0 && (
            <div className="card stack cross-sites">
              <div className="small">
                <b>Follow on another site</b>
                <span className="muted">
                  {" "}
                  — the same creators on a site that has them too (Patreon to Patreon, OnlyFans to OnlyFans...), matched by
                  their ID or name on the platform. Handy when a site's files are down. Uses the "also download" choice above.
                </span>
              </div>
              <div className="row gap wrap">
                {pairs.map((p) => (
                  <button
                    key={`${p.from}>${p.to}`}
                    className="btn small"
                    disabled={cross.isPending}
                    title={`${p.count} ${label(p.from)} favorites of ${p.services.join(", ")}`}
                    onClick={async () =>
                      await ask(
                        `Look up your ${p.count} ${label(p.from)} favorites (${p.services.join(", ")}) on ${label(p.to)} and follow the ones it has${backfill ? ", downloading everything they've posted" : ""}?`,
                      ) && cross.mutate(p)
                    }
                  >
                    {cross.isPending && cross.variables?.from === p.from && cross.variables?.to === p.to && <span className="spinner" />}
                    {label(p.from)} → {label(p.to)} ({p.count})
                  </button>
                ))}
              </div>
              {crossResult && (
                <div className="small">
                  {label(crossResult.from)} → {label(crossResult.to)}: {crossResult.r.found} of {crossResult.r.checked} found,{" "}
                  {crossResult.r.followed} newly followed.
                  {crossResult.r.missing.length > 0 && (
                    <details>
                      <summary className="muted">
                        {crossResult.r.missing.length} not on {label(crossResult.to)}
                      </summary>
                      <div className="muted">{crossResult.r.missing.join(", ")}</div>
                    </details>
                  )}
                  {crossResult.r.failed.length > 0 && (
                    <div className="err">
                      {crossResult.r.failed.length} couldn't be checked (site errors), try again later: {crossResult.r.failed.join(", ")}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
          {unfollowedCount > 0 && (
            <div className="toolbar">
              <span className="search-wrap">
                <input
                  className={`search${favQ ? " has-value active-filter" : ""}`}
                  placeholder="🔍 Filter by name or id…"
                  value={favQ}
                  onChange={(e) => setFavQ(e.target.value)}
                />
                {favQ && (
                  <button type="button" className="icon-btn search-clear" title="Clear the filter" onClick={() => setFavQ("")}>
                    ✕
                  </button>
                )}
              </span>
              <select value={favSort} onChange={(e) => setFavSort(e.target.value)} title="Order">
                <option value="updated">Recently updated</option>
                <option value="favorited">Recently favorited</option>
                <option value="site">The sites' order</option>
                <option value="name">Name</option>
                <option value="popular">Most favorited</option>
                <option value="posts">Most posts</option>
              </select>
              {favQ && (
                <span className="muted small">
                  {favCreators.length} of {unfollowedCount}
                </span>
              )}
            </div>
          )}
          {creators.data && favCreators.length === 0 && (
            <div className="empty">
              {favQ
                ? "No favorite creators match."
                : loggedIn.length
                  ? "Every favorite creator is already followed."
                  : "No favorites read yet."}
            </div>
          )}
          <div className="fav-list">
            {favCreators.map((f) => {
              const c = f.creator;
              return (
                <div
                  key={`${c.site}:${c.service}:${c.id}`}
                  className="fav-row"
                  onContextMenu={(e) => menu({ site: c.site, service: c.service, id: c.id, name: c.displayName || c.name }, e)}
                >
                  <Link to={`/c/${c.site}/${c.service}/${encodeURIComponent(c.id)}`} state={linkState} className="row gap follow-name">
                    <Thumb url={c.avatarUrl} thumbhash={c.avatarThumbhash} className="avatar small" fallback={c.name[0]} />
                    <span className="ellipsis">
                      {c.displayName || c.name}
                      <div className="muted small row gap-xs">
                        {c.service} ·
                        {(f.sites?.length ? f.sites : [{ site: c.site, creatorId: c.id, followed: false, favorited: true }]).map((m) => (
                          <span
                            key={m.site}
                            role="link"
                            className={`site-chip${m.favorited ? " followed" : ""}`}
                            title={`${label(m.site)}${m.favorited ? " (in your favorites there)" : ""}: open this creator there`}
                            onClick={(e) => {
                              e.preventDefault();
                              e.stopPropagation();
                              nav(`/c/${m.site}/${c.service}/${encodeURIComponent(m.creatorId)}`, { state: linkState });
                            }}
                          >
                            <SourceIcon site={m.site} url="" />
                          </span>
                        ))}
                        {c.postCount != null && <> · {c.postCount} posts</>}
                        {c.updated > 0 && <> · updated {formatRelative(c.updated)}</>}
                      </div>
                    </span>
                  </Link>
                  <div className="cell-actions">
                    <button className="btn small primary" onClick={() => follow(f, false)} title="Follow; new posts download automatically">
                      + Follow
                    </button>
                    <button className="btn small" onClick={() => follow(f, true)} title="Follow and download everything they've posted">
                      Follow + download all
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </>
      )}

      {tab === "posts" && (
        <>
          <div className="row gap wrap">
            <button
              className="btn primary"
              disabled={!favPosts.some((p) => p.state?.state !== "complete") || act.isPending}
              onClick={() =>
                act.mutate(async () => {
                  const n = await api.downloadFavoritePosts();
                  notify(n ? `Queued ${n} files from favorite posts.` : "All favorite posts are already downloaded or queued.");
                })
              }
            >
              ⤓ Download all favorite posts
            </button>
            <span className="muted small">
              {favPosts.filter((p) => p.state?.state === "complete").length} of {favPosts.length} downloaded
            </span>
          </div>
          {posts.isLoading && <div className="muted pad"><span className="spinner" /> Loading…</div>}
          {posts.data && favPosts.length === 0 && <div className="empty">No favorite posts read yet.</div>}
          <div className="grid posts">
            {favPosts.map((lp) => (
              <PostCard
                key={`${lp.post.site}:${lp.post.service}:${lp.post.creatorId}:${lp.post.id}`}
                post={lp.post}
                state={lp.state ?? undefined}
                showCreator
                onDownload={(p: Post) =>
                  act.mutate(async () => {
                    const n = await api.downloadPost(ref(p.site, p.service, p.creatorId), p.id);
                    notify(n ? `Queued ${n} files` : "Nothing to download: everything is on disk or already in the queue");
                  })
                }
              />
            ))}
          </div>
        </>
      )}
    </div>
  );
}
