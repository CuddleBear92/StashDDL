import { Link } from "react-router-dom";
import { useLinkState } from "../lib/nav";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type BlacklistEntry } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { formatRelative } from "../lib/media";
import { Thumb } from "../components/Thumb";
import { refreshCreatorState } from "../components/CreatorMenu";

export function BlacklistPage() {
  const linkState = useLinkState();
  const qc = useQueryClient();
  const list = useQuery({ queryKey: ["blacklist"], queryFn: api.blacklist });
  useTauriEvent("blacklist-changed", () => qc.invalidateQueries({ queryKey: ["blacklist"] }));
  const unblock = useMutation({
    mutationFn: (b: BlacklistEntry) => api.blacklistRemove(ref(b.site, b.service, b.creatorId)),
    onSettled: () => refreshCreatorState(qc),
  });
  const items = list.data ?? [];
  return (
    <div className="page">
      <header className="page-head">
        <h1>Blacklist</h1>
        <p className="muted">
          Blacklisted creators are hidden from creator search and post feeds and can't be followed. Right-click a creator
          anywhere to add them. Files you already downloaded are kept.
        </p>
      </header>
      {items.length === 0 && <div className="empty">No blacklisted creators.</div>}
      <table className="table">
        <tbody>
          {items.map((b) => (
            <tr key={`${b.site}:${b.service}:${b.creatorId}`}>
              <td>
                <Link to={`/c/${b.site}/${b.service}/${encodeURIComponent(b.creatorId)}`} state={linkState} className="row gap">
                  <Thumb url={b.avatarUrl} className="avatar small" fallback={b.name[0]} />
                  <span>
                    {b.name}
                    <div className="muted small">
                      {b.site} · {b.service}
                    </div>
                  </span>
                </Link>
              </td>
              <td className="muted small">added {formatRelative(b.addedAt)}</td>
              <td>
                <div className="cell-actions">
                  <button className="btn small" onClick={() => unblock.mutate(b)}>
                    Remove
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
