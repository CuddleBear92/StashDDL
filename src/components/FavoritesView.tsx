import { useState } from "react";
import { Link } from "react-router-dom";
import { useLinkState } from "../lib/nav";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type FavoriteCreator, type Post } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatRelative } from "../lib/media";
import { useSites } from "../lib/site";
import { Thumb } from "./Thumb";
import { PostCard } from "./PostCard";
import { notify } from "./Toasts";
import { useCreatorMenu } from "./CreatorMenu";

/**
 * Favorites/bookmarks from the logged-in accounts on every site, in one list.
 * Creators you follow drop out of the list; posts show their download state.
 */
export function FavoritesView() {
  const linkState = useLinkState();
  const qc = useQueryClient();
  const sites = useSites();
  const menu = useCreatorMenu();
  const [tab, setTab] = useState<"creators" | "posts">("creators");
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
  const reload = useMutation({
    mutationFn: () => api.refreshFavorites(),
    onSettled: refresh,
  });

  const label = (id: string) => sites.data?.find((s) => s.id === id)?.label ?? id;
  const st = status.data ?? [];
  const loggedIn = st.filter((s) => s.loggedIn);
  const favCreators = creators.data ?? [];
  const favPosts = posts.data ?? [];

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
                Log in on the <Link className="link" to="/accounts">Accounts</Link> page to read your favorites and bookmarks from each site.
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
          Favorite creators ({favCreators.length} not followed)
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
              disabled={favCreators.length === 0 || act.isPending}
              onClick={() =>
                confirm(
                  `Follow all ${favCreators.length} favorite creators${backfill ? " and download everything they've posted" : ""}?`,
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
          {creators.data && favCreators.length === 0 && (
            <div className="empty">
              {loggedIn.length ? "Every favorite creator is already followed." : "No favorites read yet."}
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
                      <div className="muted small">
                        {label(c.site)} · {c.service}
                        {c.postCount != null && <> · {c.postCount} posts</>}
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
