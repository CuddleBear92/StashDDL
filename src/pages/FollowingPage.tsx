import { appCreatorPath } from "../lib/nav";
import { useMemo } from "react";
import { RevealHeader } from "../components/RevealHeader";
import { ask } from "../lib/ask";
import { useUrlState } from "../lib/urlState";
import { Link, useNavigate } from "react-router-dom";
import { SITE_LABELS } from "../lib/site";
import { SourceIcon } from "../components/SourceIcon";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type BooruKey, type ManagedCreator } from "../lib/api";
import { BooruMiniList } from "../components/Boorus";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatDate, formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { Ring } from "../components/Ring";
import { notify } from "../components/Toasts";
import { useCreatorMenu } from "../components/CreatorMenu";
import { FavoritesView } from "../components/FavoritesView";
import { HydrusCreatorsView } from "../components/HydrusCreatorsView";
import { SuggestionsView, useSuggestionCount } from "../components/VersionSuggestionsView";

type Filter = "all" | "following" | "notFollowing" | "booru" | "favorites" | "hydrus" | "suggested";
type SortKey = "follow" | "name" | "posts" | "latest" | "downloaded" | "disk" | "total" | "boorus" | "checked" | "auto" | "on";

const keyOf = (c: ManagedCreator) => `${c.site}:${c.service}:${c.creatorId}`;
/** The row's follow: on its own site, else on another of its sites. */
const subOf = (c: ManagedCreator) => c.subscription ?? c.subscriptions[0] ?? null;
/** Every site's copy of the row's creator, as refs. */
const refsOf = (c: ManagedCreator) => c.sites.map((m) => ref(m.site, m.service ?? c.service, m.creatorId));
const subRefs = (c: ManagedCreator) => c.subscriptions.map((x) => ref(x.site, x.service, x.creatorId));
const pctOf = (c: ManagedCreator) => (c.stats.postsWithFiles > 0 ? c.stats.completePosts / c.stats.postsWithFiles : 0);

/**
 * One row per person: rows whose accounts are linked (Patreon + Fanbox…,
 * `accountGroup`) merge into the one followed (else with the most on disk).
 * Stats add up; the other accounts' sites show after the row's own.
 */
function mergeLinked(all: ManagedCreator[]): ManagedCreator[] {
  const groups = new Map<string, ManagedCreator[]>();
  const out: (ManagedCreator | string)[] = [];
  for (const c of all) {
    if (!c.accountGroup) {
      out.push(c);
      continue;
    }
    const g = groups.get(c.accountGroup);
    if (g) g.push(c);
    else {
      groups.set(c.accountGroup, [c]);
      out.push(c.accountGroup);
    }
  }
  return out.map((x) => {
    if (typeof x !== "string") return x;
    const g = groups.get(x)!;
    if (g.length === 1) return g[0];
    const [main, ...rest] = [...g].sort(
      (a, b) => b.subscriptions.length - a.subscriptions.length || b.stats.diskBytes - a.stats.diskBytes,
    );
    const st = { ...main.stats };
    for (const o of rest) {
      const s = o.stats;
      st.postCount = st.postCount != null && s.postCount != null ? st.postCount + s.postCount : null;
      st.latestPost = Math.max(st.latestPost, s.latestPost);
      st.pending = st.pending || s.pending;
      for (const k of [
        "postsKnown", "images", "videos", "otherFiles", "totalFiles", "totalBytes", "sizedFiles",
        "postsWithFiles", "completePosts", "partialPosts", "diskBytes", "filesOnDisk", "lowqFiles",
      ] as const)
        st[k] += s[k];
    }
    return {
      ...main,
      stats: st,
      sites: [...main.sites, ...rest.flatMap((o) => o.sites.map((m) => ({ ...m, service: o.service })))],
      subscriptions: [...main.subscriptions, ...rest.flatMap((o) => o.subscriptions)],
      boorus: [...main.boorus, ...rest.flatMap((o) => o.boorus).filter((r) => !main.boorus.some((m) => m.booru === r.booru))],
      booruFollowed: g.some((o) => o.booruFollowed),
      linked: rest,
    };
  });
}

/** Value each column sorts by. */
const sortValue: Record<SortKey, (c: ManagedCreator) => number | string> = {
  follow: (c) => (c.subscriptions.length ? 1 : 0),
  name: (c) => c.name.toLowerCase(),
  posts: (c) => c.stats.postCount ?? c.stats.postsKnown,
  latest: (c) => c.stats.latestPost,
  downloaded: (c) => pctOf(c) * 1e9 + c.stats.completePosts,
  disk: (c) => c.stats.diskBytes,
  total: (c) => c.stats.totalBytes,
  boorus: (c) => (c.booruFollowed ? 1000 : 0) + c.boorus.length,
  checked: (c) => Math.max(-1, ...c.subscriptions.map((x) => x.lastChecked ?? -1)),
  auto: (c) => (c.subscriptions.length ? (c.subscriptions.some((x) => x.autoDownload) ? 2 : 1) : 0),
  on: (c) => (c.subscriptions.length ? (c.subscriptions.some((x) => x.enabled) ? 2 : 1) : 0),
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
  const suggestionCount = useSuggestionCount();
  // Lists other than the table of creators.
  const own = filter === "favorites" || filter === "hydrus" || filter === "suggested";
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["managedCreators"] });
    qc.invalidateQueries({ queryKey: ["subscriptions"] });
    qc.invalidateQueries({ queryKey: ["followed"] });
  };
  useTauriEvent("subscriptions-changed", refresh);
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["managedCreators"] }));
  useTauriEvent("creator-stats-ready", () => qc.invalidateQueries({ queryKey: ["managedCreators"] }));

  const syncAll = useMutation({ mutationFn: api.syncAll, onSuccess: () => notify("Checking all followed creators…") });
  const linkAll = useMutation({
    mutationFn: api.linkAllMyCreators,
    onSuccess: (r) =>
      notify(
        r.checked === 0
          ? "Every creator is already looked up on the other sites."
          : `Found ${r.found} more site ${r.found === 1 ? "copy" : "copies"} in ${r.checked} lookups${r.failed ? ` (${r.failed} failed; try again later)` : ""}.`,
      ),
    onError: (e) => notify(String(e), "err"),
    onSettled: refresh,
  });
  const act = useMutation({
    mutationFn: (f: () => Promise<unknown>) => f(),
    onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });

  const all = useMemo(() => mergeLinked(data.data ?? []), [data.data]);
  const booruFollowedCount = all.filter((c) => c.booruFollowed).length;
  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    const list = all.filter(
      (c) =>
        (filter === "all" ||
          (filter === "booru" ? c.booruFollowed : (filter === "following") === c.subscriptions.length > 0)) &&
        (!needle || c.name.toLowerCase().includes(needle) || c.sites.some((m) => m.creatorId.toLowerCase() === needle)),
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

  const followedCount = all.filter((c) => c.subscriptions.length).length;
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

  // A row is one creator on all its sites: following follows it on the
  // row's own site (the others are used for load sharing and fallback);
  // unfollowing, checking and the switches act on every site it's followed on.
  const toggleFollow = async (c: ManagedCreator, follow: boolean) => {
    if (follow) {
      act.mutate(async () => {
        await api.subscribe(ref(c.site, c.service, c.creatorId), false);
        notify(`Following ${c.name}. New posts will download.`);
      });
    } else if (await ask(`Unfollow ${c.name}${c.subscriptions.length > 1 ? ` on all ${c.subscriptions.length} sites` : ""}? Files already downloaded are kept.`)) {
      act.mutate(() => Promise.all(subRefs(c).map((r) => api.unsubscribe(r))));
    }
  };

  return (
    <div className="page">
      <RevealHeader>
      <header className="page-head">
        <h1>My Creator</h1>
        <div className="row gap wrap">
          <button className="btn primary" onClick={() => syncAll.mutate()}>
            ⟳ Check all followed now
          </button>
          <button
            className="btn"
            disabled={linkAll.isPending}
            title="Look up each creator in My Creator on the other active sites where no match is known yet, so their sites merge into one row"
            onClick={() => linkAll.mutate()}
          >
            {linkAll.isPending ? "Looking up on other sites…" : "Find on other sites"}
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
                ...(booruFollowedCount ? [["booru", `Booru followed (${booruFollowedCount})`] as [Filter, string]] : []),
                ["favorites", "★ Site favorites"],
                ...((settings.data?.hydrus.clients.length ?? 0) > 0 ? [["hydrus", "Hydrus"] as [Filter, string]] : []),
                ["suggested", `💡 Suggestions${suggestionCount ? ` (${suggestionCount})` : ""}`],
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
      </RevealHeader>

      {filter === "favorites" && <FavoritesView />}
      {filter === "hydrus" && settings.data && <HydrusCreatorsView all={all} q={q} settings={settings.data} />}
      {filter === "suggested" && <SuggestionsView q={q} />}
      {!own && data.isLoading && <div className="muted pad"><span className="spinner" /> Reading your library…</div>}
      {!own && data.data && all.length === 0 && (
        <div className="empty">
          Nothing here yet. Follow a creator or download something, or import your favorites from the{" "}
          <Link to="/settings#accounts">Settings → Accounts</Link>.
        </div>
      )}
      {!own && rows.length > 0 && (
        <div className="follow-list">
          <div className="follow-row follow-head muted small">
            {header("follow", "Follow", "Sort by follow state")}
            <span />
            {header("name", "Creator")}
            {header("posts", "Posts")}
            {header("latest", "Latest post")}
            {header("downloaded", "Downloaded", "Sort by % of posts downloaded")}
            {header("disk", "Storage", "Sort by size on disk")}
            {header("boorus", "Boorus", "Sort by booru follow, then how many boorus have them")}
            {header("checked", "Last check")}
            {header("auto", "Auto", "Sort by auto-download")}
            {header("on", "On", "Sort by scheduled checks on/off")}
            <span />
          </div>
          {rows.map((c) => (
            <Row
              key={keyOf(c)}
              booruLink={(b) => `${appCreatorPath(c.site, c.service, c.creatorId)}?booru=${b}`}
              c={c}
              onFollow={(v) => toggleFollow(c, v)}
              onMenu={(e) => menu({ site: c.site, service: c.service, id: c.creatorId, name: c.name }, e)}
              onDownload={() =>
                act.mutate(async () => {
                  // Every site's copy: posts one site lacks come from another,
                  // and files already there from another site are left out.
                  for (const r of refsOf(c)) await api.downloadCreator(r);
                  notify(`Queueing everything from ${c.name} that isn't downloaded yet…`);
                })
              }
              onCheck={() => act.mutate(() => Promise.all(subRefs(c).map((r) => api.syncSubscription(r))))}
              onPatch={(patch) => act.mutate(() => Promise.all(subRefs(c).map((r) => api.updateSubscription(r, patch))))}
            />
          ))}
        </div>
      )}
      {!own && data.data && all.length > 0 && rows.length === 0 && <div className="empty">No creators match.</div>}
    </div>
  );
}

function Row({
  c,
  booruLink,
  onFollow,
  onMenu,
  onDownload,
  onCheck,
  onPatch,
}: {
  c: ManagedCreator;
  booruLink: (b: BooruKey) => string;
  onFollow: (v: boolean) => void;
  onMenu: (e: React.MouseEvent) => void;
  onDownload: () => void;
  onCheck: () => void;
  onPatch: (p: { enabled?: boolean; autoDownload?: boolean }) => void;
}) {
  const st = c.stats;
  const s = subOf(c);
  const subs = c.subscriptions;
  const postFrac = pctOf(c);
  // Bytes ring only when every file's size is known.
  const sizesKnown = st.totalFiles > 0 && st.sizedFiles === st.totalFiles && st.totalBytes > 0;
  const byteFrac = sizesKnown ? Math.min(1, st.diskBytes / st.totalBytes) : null;
  const posts = st.postCount ?? st.postsKnown;
  const incomplete = st.postCount != null && st.postsKnown < st.postCount;
  const link = appCreatorPath(c.site, c.service, c.creatorId);
  const r = ref(c.site, c.service, c.creatorId);
  const nav = useNavigate();

  return (
    <div className={`follow-row ${s && !subs.some((x) => x.enabled) ? "dim" : ""}`} onContextMenu={onMenu}>
      <input
        type="checkbox"
        title={s ? "Following. Untick to unfollow." : "Not followed. Tick to follow (new posts download automatically)."}
        checked={!!s}
        onChange={(e) => onFollow(e.target.checked)}
      />
      <Ring
        outer={postFrac}
        inner={byteFrac}
        label={st.pending ? "…" : `${Math.round(postFrac * 100)}%`}
        title={
          `${st.completePosts} of ${st.postsWithFiles} posts fully downloaded${st.partialPosts ? `, ${st.partialPosts} partly` : ""}` +
          (byteFrac != null ? `\nInner ring: ${Math.round(byteFrac * 100)}% of the bytes` : "")
        }
      />
      <Link to={link} className="row gap follow-name">
        <Thumb url={c.avatarUrl} thumbhash={c.avatarThumbhash} className="avatar small" fallback={c.name[0]} />
        <span className="ellipsis">
          {c.name}
          <div className="muted small row gap-xs">
            {c.service}
            {c.linked?.length ? ` + ${c.linked.map((o) => o.service).join(" + ")}` : ""} ·
            {c.sites.map((m) => (
              <span
                key={`${m.service ?? c.service}:${m.site}:${m.creatorId}`}
                role="link"
                className={`site-chip${m.followed ? " followed" : ""}`}
                title={`${SITE_LABELS[m.site]}${m.service ? ` (${m.service})` : ""}${m.followed ? " (followed)" : ""}: open this creator there`}
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  nav(appCreatorPath(m.site, m.service ?? c.service, m.creatorId));
                }}
              >
                <SourceIcon site={m.site} url="" />
                {m.service && <span className="svc">{m.service}</span>}
              </span>
            ))}
          </div>
        </span>
      </Link>
      <span>
        {posts.toLocaleString()} posts
        <div className="muted small">
          {st.pending ? (
            <span title="Still counting this creator's files">counting…</span>
          ) : (
            <>
              🖼 {st.images.toLocaleString()} · ▶ {st.videos.toLocaleString()}
              {st.otherFiles > 0 && <> · 📄 {st.otherFiles.toLocaleString()}</>}
            </>
          )}
        </div>
        {incomplete && !st.pending && (
          <div className="muted small">
            stats from {st.postsKnown} ·{" "}
            <button className="link small" onClick={() => api.refreshCreatorPosts(r)}>
              refresh
            </button>
          </div>
        )}
      </span>
      <span>{st.pending ? "…" : st.latestPost ? formatDate(st.latestPost) : "—"}</span>
      <span>
        {st.pending ? "…" : `${st.completePosts.toLocaleString()} / ${st.postsWithFiles.toLocaleString()}`}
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
      <BooruMiniList rows={c.boorus} followed={c.booruFollowed} link={booruLink} />
      <span>
        {s ? (
          <>
            {formatRelative(Math.max(...subs.map((x) => x.lastChecked ?? 0)))}
            {s.lastNewAt > 0 && (
              <div className="muted small">
                {s.lastNewCount} new {formatRelative(s.lastNewAt)}
              </div>
            )}
            {subs
              .filter((x) => x.lastError)
              .map((x) => (
                <div key={x.site} className="err small" title={`${SITE_LABELS[x.site]}: ${x.lastError}`}>
                  ⚠ {subs.length > 1 && `${SITE_LABELS[x.site]}: `}
                  {x.lastError!.slice(0, 40)}
                </div>
              ))}
          </>
        ) : (
          <span className="muted small">not followed</span>
        )}
      </span>
      {s ? (
        <input type="checkbox" checked={subs.some((x) => x.autoDownload)} onChange={(e) => onPatch({ autoDownload: e.target.checked })} />
      ) : (
        <span className="muted">—</span>
      )}
      {s ? (
        <input type="checkbox" checked={subs.some((x) => x.enabled)} onChange={(e) => onPatch({ enabled: e.target.checked })} />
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
