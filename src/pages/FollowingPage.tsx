import { useMemo } from "react";
import { ask } from "../lib/ask";
import { useUrlState } from "../lib/urlState";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type ManagedCreator } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatDate, formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { Ring } from "../components/Ring";
import { notify } from "../components/Toasts";
import { useCreatorMenu } from "../components/CreatorMenu";
import { FavoritesView } from "../components/FavoritesView";

type Filter = "all" | "following" | "notFollowing" | "favorites";
type SortKey = "follow" | "name" | "posts" | "latest" | "downloaded" | "disk" | "total" | "checked" | "auto" | "on";

const keyOf = (c: ManagedCreator) => `${c.site}:${c.service}:${c.creatorId}`;
const pctOf = (c: ManagedCreator) => (c.stats.postsWithFiles > 0 ? c.stats.completePosts / c.stats.postsWithFiles : 0);

/** Value each column sorts by. */
const sortValue: Record<SortKey, (c: ManagedCreator) => number | string> = {
  follow: (c) => (c.subscription ? 1 : 0),
  name: (c) => c.name.toLowerCase(),
  posts: (c) => c.stats.postCount ?? c.stats.postsKnown,
  latest: (c) => c.stats.latestPost,
  downloaded: (c) => pctOf(c) * 1e9 + c.stats.completePosts,
  disk: (c) => c.stats.diskBytes,
  total: (c) => c.stats.totalBytes,
  checked: (c) => c.subscription?.lastChecked ?? -1,
  auto: (c) => (c.subscription ? (c.subscription.autoDownload ? 2 : 1) : 0),
  on: (c) => (c.subscription ? (c.subscription.enabled ? 2 : 1) : 0),
};

/** Followed creators and everyone you've downloaded from, with stats. */
export function FollowingPage() {
  const qc = useQueryClient();
  const menu = useCreatorMenu();
  // Filter, search and sort live in the URL, so coming back here restores them.
  const [filterParam, setFilterParam] = useUrlState("filter", "all");
  const filter = filterParam as Filter;
  const setFilter = (f: Filter) => setFilterParam(f);
  const [q, setQ] = useUrlState("q");
  const [sortParam, setSortParam] = useUrlState("sort", "follow-desc");
  const sort = useMemo(() => {
    const [key, dir] = sortParam.split("-");
    return { key: key as SortKey, desc: dir !== "asc" };
  }, [sortParam]);
  const setSort = (f: (s: { key: SortKey; desc: boolean }) => { key: SortKey; desc: boolean }) => {
    const n = f(sort);
    setSortParam(`${n.key}-${n.desc ? "desc" : "asc"}`);
  };
  const data = useQuery({ queryKey: ["managedCreators"], queryFn: api.managedCreators, refetchInterval: 15_000 });
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["managedCreators"] });
    qc.invalidateQueries({ queryKey: ["subscriptions"] });
    qc.invalidateQueries({ queryKey: ["followed"] });
  };
  useTauriEvent("subscriptions-changed", refresh);
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["managedCreators"] }));

  const syncAll = useMutation({ mutationFn: api.syncAll, onSuccess: () => notify("Checking all followed creators…") });
  const act = useMutation({
    mutationFn: (f: () => Promise<unknown>) => f(),
    onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });

  const all = data.data ?? [];
  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    const list = all.filter(
      (c) =>
        (filter === "all" || (filter === "following") === !!c.subscription) &&
        (!needle || c.name.toLowerCase().includes(needle) || c.creatorId.toLowerCase() === needle),
    );
    const f = sortValue[sort.key];
    return [...list].sort((a, b) => {
      const va = f(a);
      const vb = f(b);
      const cmp = typeof va === "string" ? va.localeCompare(vb as string) : (va as number) - (vb as number);
      // Ties fall back to name, always A→Z.
      return (sort.desc ? -cmp : cmp) || a.name.localeCompare(b.name);
    });
  }, [all, filter, q, sort]);

  const followedCount = all.filter((c) => c.subscription).length;
  const totals = rows.reduce(
    (a, c) => ({ disk: a.disk + c.stats.diskBytes, complete: a.complete + c.stats.completePosts, posts: a.posts + c.stats.postsWithFiles }),
    { disk: 0, complete: 0, posts: 0 },
  );

  const header = (k: SortKey, label: string, title?: string) => (
    <button
      className={`sort-head ${sort.key === k ? "active" : ""}`}
      title={title ?? `Sort by ${label.toLowerCase()}`}
      onClick={() => setSort((s) => (s.key === k ? { key: k, desc: !s.desc } : { key: k, desc: k !== "name" }))}
    >
      {label}
      {sort.key === k && <span className="sort-arrow">{sort.desc ? "▼" : "▲"}</span>}
    </button>
  );

  const toggleFollow = async (c: ManagedCreator, follow: boolean) => {
    const r = ref(c.site, c.service, c.creatorId);
    if (follow) {
      act.mutate(async () => {
        await api.subscribe(r, false);
        notify(`Following ${c.name}. New posts will download.`);
      });
    } else if (await ask(`Unfollow ${c.name}? Files already downloaded are kept.`)) {
      act.mutate(() => api.unsubscribe(r));
    }
  };

  return (
    <div className="page">
      <header className="page-head">
        <h1>My creators</h1>
        <div className="row gap wrap">
          <button className="btn primary" onClick={() => syncAll.mutate()}>
            ⟳ Check all followed now
          </button>
          <span className="muted small">
            {followedCount} followed · {all.length - followedCount} downloaded only · {totals.complete.toLocaleString()} of{" "}
            {totals.posts.toLocaleString()} posts downloaded · {formatBytes(totals.disk)} on disk · followed creators are checked
            every {formatInterval(settings.data?.checkIntervalHours)} · <a className="link" onClick={() => setFilter("favorites")}>site favorites</a>
          </span>
        </div>
        <div className="row gap wrap">
          <div className="tabs compact">
            {(
              [
                ["all", `All (${all.length})`],
                ["following", `Following (${followedCount})`],
                ["notFollowing", `Not followed (${all.length - followedCount})`],
                ["favorites", "★ Site favorites"],
              ] as [Filter, string][]
            ).map(([f, label]) => (
              <button key={f} className={filter === f ? "active" : ""} onClick={() => setFilter(f)}>
                {label}
              </button>
            ))}
          </div>
          {filter !== "favorites" && (
            <input className="search" placeholder="Search creators…" value={q} onChange={(e) => setQ(e.target.value)} />
          )}
        </div>
      </header>

      {filter === "favorites" && <FavoritesView />}
      {filter !== "favorites" && data.isLoading && <div className="muted pad"><span className="spinner" /> Reading your library…</div>}
      {filter !== "favorites" && data.data && all.length === 0 && (
        <div className="empty">
          Nothing here yet. Follow a creator or download something, or import your favorites from the{" "}
          <Link to="/accounts">Accounts</Link> page.
        </div>
      )}
      {filter !== "favorites" && rows.length > 0 && (
        <div className="follow-list">
          <div className="follow-row follow-head muted small">
            {header("follow", "Follow", "Sort by follow state")}
            <span />
            {header("name", "Creator")}
            {header("posts", "Posts")}
            {header("latest", "Latest post")}
            {header("downloaded", "Downloaded", "Sort by % of posts downloaded")}
            {header("disk", "Storage", "Sort by size on disk")}
            {header("checked", "Last check")}
            {header("auto", "Auto", "Sort by auto-download")}
            {header("on", "On", "Sort by scheduled checks on/off")}
            <span />
          </div>
          {rows.map((c) => (
            <Row
              key={keyOf(c)}
              c={c}
              onFollow={(v) => toggleFollow(c, v)}
              onMenu={(e) => menu({ site: c.site, service: c.service, id: c.creatorId, name: c.name }, e)}
              onDownload={() =>
                act.mutate(async () => {
                  await api.downloadCreator(ref(c.site, c.service, c.creatorId));
                  notify(`Queueing everything from ${c.name} that isn't downloaded yet…`);
                })
              }
              onCheck={() => act.mutate(() => api.syncSubscription(ref(c.site, c.service, c.creatorId)))}
              onPatch={(patch) => act.mutate(() => api.updateSubscription(ref(c.site, c.service, c.creatorId), patch))}
            />
          ))}
        </div>
      )}
      {filter !== "favorites" && data.data && all.length > 0 && rows.length === 0 && <div className="empty">No creators match.</div>}
    </div>
  );
}

function Row({
  c,
  onFollow,
  onMenu,
  onDownload,
  onCheck,
  onPatch,
}: {
  c: ManagedCreator;
  onFollow: (v: boolean) => void;
  onMenu: (e: React.MouseEvent) => void;
  onDownload: () => void;
  onCheck: () => void;
  onPatch: (p: { enabled?: boolean; autoDownload?: boolean }) => void;
}) {
  const st = c.stats;
  const s = c.subscription;
  const postFrac = pctOf(c);
  // Bytes ring only when every file's size is known.
  const sizesKnown = st.totalFiles > 0 && st.sizedFiles === st.totalFiles && st.totalBytes > 0;
  const byteFrac = sizesKnown ? Math.min(1, st.diskBytes / st.totalBytes) : null;
  const posts = st.postCount ?? st.postsKnown;
  const incomplete = st.postCount != null && st.postsKnown < st.postCount;
  const link = `/c/${c.site}/${c.service}/${encodeURIComponent(c.creatorId)}`;
  const r = ref(c.site, c.service, c.creatorId);

  return (
    <div className={`follow-row ${s && !s.enabled ? "dim" : ""}`} onContextMenu={onMenu}>
      <input
        type="checkbox"
        title={s ? "Following. Untick to unfollow." : "Not followed. Tick to follow (new posts download automatically)."}
        checked={!!s}
        onChange={(e) => onFollow(e.target.checked)}
      />
      <Ring
        outer={postFrac}
        inner={byteFrac}
        label={`${Math.round(postFrac * 100)}%`}
        title={
          `${st.completePosts} of ${st.postsWithFiles} posts fully downloaded${st.partialPosts ? `, ${st.partialPosts} partly` : ""}` +
          (byteFrac != null ? `\nInner ring: ${Math.round(byteFrac * 100)}% of the bytes` : "")
        }
      />
      <Link to={link} className="row gap follow-name">
        <Thumb url={c.avatarUrl} thumbhash={c.avatarThumbhash} className="avatar small" fallback={c.name[0]} />
        <span className="ellipsis">
          {c.name}
          <div className="muted small">
            {c.site} · {c.service}
          </div>
        </span>
      </Link>
      <span>
        {posts.toLocaleString()} posts
        <div className="muted small">
          🖼 {st.images.toLocaleString()} · ▶ {st.videos.toLocaleString()}
          {st.otherFiles > 0 && <> · 📄 {st.otherFiles.toLocaleString()}</>}
        </div>
        {incomplete && (
          <div className="muted small">
            stats from {st.postsKnown} ·{" "}
            <button className="link small" onClick={() => api.refreshCreatorPosts(r)}>
              refresh
            </button>
          </div>
        )}
      </span>
      <span>{st.latestPost ? formatDate(st.latestPost) : "—"}</span>
      <span>
        {st.completePosts.toLocaleString()} / {st.postsWithFiles.toLocaleString()}
        {st.partialPosts > 0 && <div className="muted small">{st.partialPosts} partial</div>}
        {st.lowqFiles > 0 && (
          <div className="warn-text small" title="Saved in lower quality because the original couldn't be downloaded">
            {st.lowqFiles} lower quality
          </div>
        )}
      </span>
      <span>
        {formatBytes(st.diskBytes)}
        <div className="muted small">
          {st.totalFiles === 0
            ? ""
            : sizesKnown
              ? `of ${formatBytes(st.totalBytes)}`
              : st.sizedFiles > 0
                ? `of ${formatBytes(st.totalBytes)}+ (some sizes unknown)`
                : "total size unknown"}
        </div>
      </span>
      <span>
        {s ? (
          <>
            {formatRelative(s.lastChecked)}
            {s.lastNewAt > 0 && (
              <div className="muted small">
                {s.lastNewCount} new {formatRelative(s.lastNewAt)}
              </div>
            )}
            {s.lastError && (
              <div className="err small" title={s.lastError}>
                ⚠ {s.lastError.slice(0, 40)}
              </div>
            )}
          </>
        ) : (
          <span className="muted small">not followed</span>
        )}
      </span>
      {s ? (
        <input type="checkbox" checked={s.autoDownload} onChange={(e) => onPatch({ autoDownload: e.target.checked })} />
      ) : (
        <span className="muted">—</span>
      )}
      {s ? (
        <input type="checkbox" checked={s.enabled} onChange={(e) => onPatch({ enabled: e.target.checked })} />
      ) : (
        <span className="muted">—</span>
      )}
      <div className="cell-actions">
        <button className="icon-btn" title="Download everything not downloaded yet" onClick={onDownload}>
          ⤓
        </button>
        <button className="icon-btn" title={s ? "Check for new posts now" : "Follow to check for new posts"} onClick={onCheck} disabled={!s}>
          ⟳
        </button>
        <button className="icon-btn" title="More (or right-click the row)" onClick={onMenu}>
          ⋯
        </button>
      </div>
    </div>
  );
}

function formatInterval(hours?: number): string {
  if (!hours) return "?";
  if (hours % 24 === 0) return hours === 24 ? "day" : `${hours / 24} days`;
  return hours === 1 ? "hour" : `${hours} hours`;
}
