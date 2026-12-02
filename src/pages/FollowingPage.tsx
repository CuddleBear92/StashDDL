import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type Subscription } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { notify } from "../components/Toasts";
import { useCreatorMenu } from "../components/CreatorMenu";

export function FollowingPage() {
  const qc = useQueryClient();
  const subs = useQuery({ queryKey: ["subscriptions"], queryFn: api.subscriptions });
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  useTauriEvent("subscriptions-changed", () => qc.invalidateQueries({ queryKey: ["subscriptions"] }));
  const invalidate = () => qc.invalidateQueries({ queryKey: ["subscriptions"] });

  const syncAll = useMutation({ mutationFn: api.syncAll, onSuccess: () => notify("Checking all followed creators…") });
  const syncOne = useMutation({
    mutationFn: (s: Subscription) => api.syncSubscription(ref(s.site, s.service, s.creatorId)),
    onSettled: invalidate,
    onError: (e) => notify(String(e), "err"),
  });
  const update = useMutation({
    mutationFn: ({ s, patch }: { s: Subscription; patch: { enabled?: boolean; autoDownload?: boolean } }) =>
      api.updateSubscription(ref(s.site, s.service, s.creatorId), patch),
    onSettled: invalidate,
  });
  const unfollow = useMutation({
    mutationFn: (s: Subscription) => api.unsubscribe(ref(s.site, s.service, s.creatorId)),
    onSettled: invalidate,
  });

  const list = subs.data ?? [];
  const menu = useCreatorMenu();
  return (
    <div className="page">
      <header className="page-head">
        <h1>Following</h1>
        <div className="row gap">
          <button className="btn primary" onClick={() => syncAll.mutate()}>
            ⟳ Check all now
          </button>
          <span className="muted small">
            {list.length} creators · checked automatically every {settings.data?.syncIntervalMinutes ?? "?"} min ·{" "}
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
      <table className="table">
        <thead>
          <tr>
            <th>Creator</th>
            <th>Last check</th>
            <th>Last new posts</th>
            <th title="Download new posts automatically">Auto-download</th>
            <th title="Include in scheduled checks">Enabled</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {list.map((s) => (
            <tr
              key={`${s.site}:${s.service}:${s.creatorId}`}
              className={s.enabled ? "" : "dim"}
              onContextMenu={(e) => menu({ site: s.site, service: s.service, id: s.creatorId, name: s.name }, e)}
            >
              <td>
                <Link to={`/c/${s.site}/${s.service}/${encodeURIComponent(s.creatorId)}`} className="row gap">
                  <Thumb url={s.avatarUrl} thumbhash={s.avatarThumbhash} className="avatar small" fallback={s.name[0]} />
                  <span>
                    {s.name}
                    <div className="muted small">
                      {s.site} · {s.service}
                    </div>
                  </span>
                </Link>
              </td>
              <td>
                {formatRelative(s.lastChecked)}
                {s.lastError && (
                  <div className="err small" title={s.lastError}>
                    ⚠ {s.lastError.slice(0, 60)}
                  </div>
                )}
              </td>
              <td>{s.lastNewAt ? `${s.lastNewCount} · ${formatRelative(s.lastNewAt)}` : "—"}</td>
              <td>
                <input
                  type="checkbox"
                  checked={s.autoDownload}
                  onChange={(e) => update.mutate({ s, patch: { autoDownload: e.target.checked } })}
                />
              </td>
              <td>
                <input
                  type="checkbox"
                  checked={s.enabled}
                  onChange={(e) => update.mutate({ s, patch: { enabled: e.target.checked } })}
                />
              </td>
              <td>
                <div className="cell-actions">
                <button className="btn small" onClick={() => syncOne.mutate(s)} disabled={syncOne.isPending}>
                  Check
                </button>
                <button
                  className="btn small ghost"
                  onClick={() => confirm(`Unfollow ${s.name}?`) && unfollow.mutate(s)}
                >
                  Unfollow
                </button>
                </div>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
