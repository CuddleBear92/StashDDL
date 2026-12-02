import { useMemo } from "react";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type CreatorStats, type Subscription } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatDate, formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { Ring } from "../components/Ring";
import { notify } from "../components/Toasts";
import { useCreatorMenu } from "../components/CreatorMenu";

const key = (s: { site: string; service: string; creatorId: string }) => `${s.site}:${s.service}:${s.creatorId}`;

export function FollowingPage() {
  const qc = useQueryClient();
  const menu = useCreatorMenu();
  const subs = useQuery({ queryKey: ["subscriptions"], queryFn: api.subscriptions });
  const stats = useQuery({ queryKey: ["subscriptionStats"], queryFn: api.subscriptionStats, refetchInterval: 15_000 });
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["subscriptions"] });
    qc.invalidateQueries({ queryKey: ["subscriptionStats"] });
  };
  useTauriEvent("subscriptions-changed", refresh);
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["subscriptionStats"] }));

  const statsBy = useMemo(() => new Map((stats.data ?? []).map((s) => [key(s), s])), [stats.data]);

  const syncAll = useMutation({ mutationFn: api.syncAll, onSuccess: () => notify("Checking all followed creators…") });
  const syncOne = useMutation({
    mutationFn: (s: Subscription) => api.syncSubscription(ref(s.site, s.service, s.creatorId)),
    onSettled: refresh,
    onError: (e) => notify(String(e), "err"),
  });
  const dlAll = useMutation({
    mutationFn: (s: Subscription) => api.downloadCreator(ref(s.site, s.service, s.creatorId)),
    onSuccess: (_, s) => notify(`Queueing everything from ${s.name} that isn't downloaded yet…`),
    onError: (e) => notify(String(e), "err"),
  });
  const update = useMutation({
    mutationFn: ({ s, patch }: { s: Subscription; patch: { enabled?: boolean; autoDownload?: boolean } }) =>
      api.updateSubscription(ref(s.site, s.service, s.creatorId), patch),
    onSettled: refresh,
  });

  const list = subs.data ?? [];
  const totals = (stats.data ?? []).reduce(
    (a, s) => ({ disk: a.disk + s.diskBytes, complete: a.complete + s.completePosts, posts: a.posts + s.postsWithFiles }),
    { disk: 0, complete: 0, posts: 0 },
  );

  return (
    <div className="page">
      <header className="page-head">
        <h1>Following</h1>
        <div className="row gap wrap">
          <button className="btn primary" onClick={() => syncAll.mutate()}>
            ⟳ Check all now
          </button>
          <span className="muted small">
            {list.length} creators · {totals.complete.toLocaleString()} of {totals.posts.toLocaleString()} posts downloaded ·{" "}
            {formatBytes(totals.disk)} on disk · checked every {settings.data?.syncIntervalMinutes ?? "?"} min ·{" "}
            <Link to="/accounts">import from site favorites</Link>
          </span>
        </div>
      </header>
      {list.length === 0 && (
        <div className="empty">
          You aren't following anyone yet. Open a creator and press <b>Follow</b>, or import your favorites from the{" "}
          <Link to="/accounts">Accounts</Link> page.
        </div>
      )}
      {list.length > 0 && (
        <div className="follow-list">
          <div className="follow-row follow-head muted small">
            <span />
            <span>Creator</span>
            <span>Posts</span>
            <span>Latest post</span>
            <span>Downloaded</span>
            <span>Storage</span>
            <span>Last check</span>
            <span title="Download new posts automatically">Auto</span>
            <span title="Include in scheduled checks">On</span>
            <span />
          </div>
          {list.map((s) => (
            <Row
              key={key(s)}
              s={s}
              st={statsBy.get(key(s))}
              onMenu={(e) => menu({ site: s.site, service: s.service, id: s.creatorId, name: s.name }, e)}
              onCheck={() => syncOne.mutate(s)}
              onDownload={() => dlAll.mutate(s)}
              onPatch={(patch) => update.mutate({ s, patch })}
              checking={syncOne.isPending && syncOne.variables?.creatorId === s.creatorId}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function Row({
  s,
  st,
  onMenu,
  onCheck,
  onDownload,
  onPatch,
  checking,
}: {
  s: Subscription;
  st?: CreatorStats;
  onMenu: (e: React.MouseEvent) => void;
  onCheck: () => void;
  onDownload: () => void;
  onPatch: (p: { enabled?: boolean; autoDownload?: boolean }) => void;
  checking: boolean;
}) {
  const postFrac = st && st.postsWithFiles > 0 ? st.completePosts / st.postsWithFiles : 0;
  // Bytes ring only when every file's size is known.
  const sizesKnown = !!st && st.totalFiles > 0 && st.sizedFiles === st.totalFiles && st.totalBytes > 0;
  const byteFrac = sizesKnown ? Math.min(1, st!.diskBytes / st!.totalBytes) : null;
  const pct = Math.round(postFrac * 100);
  const posts = st?.postCount ?? st?.postsKnown ?? 0;
  const incomplete = !!st && st.postCount != null && st.postsKnown < st.postCount;
  const link = `/c/${s.site}/${s.service}/${encodeURIComponent(s.creatorId)}`;
  const r = ref(s.site, s.service, s.creatorId);

  return (
    <div className={`follow-row ${s.enabled ? "" : "dim"}`} onContextMenu={onMenu}>
      <Ring
        outer={postFrac}
        inner={byteFrac}
        label={`${pct}%`}
        title={
          st
            ? `${st.completePosts} of ${st.postsWithFiles} posts fully downloaded${st.partialPosts ? `, ${st.partialPosts} partly` : ""}` +
              (byteFrac != null ? `\nInner ring: ${Math.round(byteFrac * 100)}% of the bytes` : "")
            : ""
        }
      />
      <Link to={link} className="row gap follow-name">
        <Thumb url={s.avatarUrl} thumbhash={s.avatarThumbhash} className="avatar small" fallback={s.name[0]} />
        <span className="ellipsis">
          {s.name}
          <div className="muted small">
            {s.site} · {s.service}
          </div>
        </span>
      </Link>
      <span>
        {posts.toLocaleString()} posts
        <div className="muted small">
          🖼 {(st?.images ?? 0).toLocaleString()} · ▶ {(st?.videos ?? 0).toLocaleString()}
          {st && st.otherFiles > 0 && <> · 📄 {st.otherFiles.toLocaleString()}</>}
        </div>
        {incomplete && (
          <div className="muted small">
            stats from {st!.postsKnown} ·{" "}
            <button className="link small" onClick={() => api.refreshCreatorPosts(r)}>
              refresh
            </button>
          </div>
        )}
      </span>
      <span>{st?.latestPost ? formatDate(st.latestPost) : "—"}</span>
      <span>
        {st ? `${st.completePosts.toLocaleString()} / ${st.postsWithFiles.toLocaleString()}` : "—"}
        {st && st.partialPosts > 0 && <div className="muted small">{st.partialPosts} partial</div>}
        {st && st.lowqFiles > 0 && (
          <div className="warn-text small" title="Saved in lower quality because the original couldn't be downloaded">
            {st.lowqFiles} lower quality
          </div>
        )}
      </span>
      <span>
        {formatBytes(st?.diskBytes ?? 0)}
        <div className="muted small">
          {!st || st.totalFiles === 0
            ? ""
            : sizesKnown
              ? `of ${formatBytes(st.totalBytes)}`
              : st.sizedFiles > 0
                ? `of ${formatBytes(st.totalBytes)}+ (some sizes unknown)`
                : "total size unknown"}
        </div>
      </span>
      <span>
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
      </span>
      <input type="checkbox" checked={s.autoDownload} onChange={(e) => onPatch({ autoDownload: e.target.checked })} />
      <input type="checkbox" checked={s.enabled} onChange={(e) => onPatch({ enabled: e.target.checked })} />
      <div className="cell-actions">
        <button className="icon-btn" title="Download everything not downloaded yet" onClick={onDownload}>
          ⤓
        </button>
        <button className="icon-btn" title="Check for new posts now" onClick={onCheck} disabled={checking}>
          {checking ? <span className="spinner" /> : "⟳"}
        </button>
        <button className="icon-btn" title="More (or right-click the row)" onClick={onMenu}>
          ⋯
        </button>
      </div>
    </div>
  );
}
