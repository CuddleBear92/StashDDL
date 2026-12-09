import { useQuery } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { api } from "../lib/api";
import { formatDate } from "../lib/media";
import { SITE_LABELS } from "../lib/site";
import { notify } from "./Toasts";

const STATUS: Record<string, string> = {
  pending: "waiting",
  sent: "sent",
  already: "already flagged",
  failed: "failed",
};

/** The broken posts reported to their sites (Settings). */
export function ReportsPanel() {
  const q = useQuery({ queryKey: ["postReports"], queryFn: api.postReports, refetchInterval: 30_000 });
  const list = q.data ?? [];
  const failed = list.some((r) => r.status === "failed");
  return (
    <details>
      <summary>
        Reports sent <span className="muted small">({list.length})</span>
      </summary>
      {list.length === 0 && <div className="muted small">Nothing reported yet.</div>}
      {failed && (
        <button
          className="btn small"
          onClick={() =>
            void api
              .retryPostReports()
              .then(() => {
                notify("Sending failed reports again…");
                void q.refetch();
              })
              .catch((e) => notify(String(e), "err"))
          }
        >
          Send failed ones again
        </button>
      )}
      <div className="version-groups">
        {list.map((r) => (
          <div key={`${r.site}/${r.service}/${r.creatorId}/${r.postId}`} className="version-group">
            <div className="row gap wrap small">
              <Link to={`/p/${r.site}/${r.service}/${r.creatorId}/${r.postId}`}>
                {SITE_LABELS[r.site]} post {r.postId}
              </Link>
              <span className={r.status === "failed" ? "err" : "muted"}>{STATUS[r.status] ?? r.status}</span>
              <span className="muted">{formatDate(r.sentAt ?? r.createdAt)}</span>
            </div>
            <div className="small">{r.reason}</div>
            {r.error && <div className="muted small">{r.error}</div>}
          </div>
        ))}
      </div>
    </details>
  );
}
