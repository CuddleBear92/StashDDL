import { useQuery } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { api } from "../lib/api";
import { formatDate } from "../lib/media";
import { SITE_LABELS } from "../lib/site";

/** Posts a site has only previews (low-resolution copies) of (Settings). */
export function PreviewPostsPanel() {
  const q = useQuery({ queryKey: ["previewPosts"], queryFn: api.previewPosts, refetchInterval: 60_000 });
  const list = q.data ?? [];
  const open = list.filter((p) => !p.resolvedAt);
  return (
    <section className="card">
      <h2>Preview-only posts</h2>
      <p className="muted small">
        Posts whose files are only low-resolution previews. Pawchive says so itself (and is trying to get the full files);
        Kemono's or cum.st's copy with the very same files is flagged too, and reported to that site when reporting broken
        posts is on. Pawchive's are read again once a day, and drop off this list when the full files arrive.
      </p>
      {list.length === 0 && <div className="muted small">None found yet.</div>}
      {list.length > 0 && (
        <details open={open.length > 0 && open.length <= 20}>
          <summary>
            {open.length} open{list.length > open.length ? `, ${list.length - open.length} resolved` : ""}
          </summary>
          <div className="version-groups">
            {list.map((p) => (
              <div key={`${p.site}/${p.service}/${p.creatorId}/${p.postId}`} className={`version-group${p.resolvedAt ? " muted" : ""}`}>
                <div className="row gap wrap small">
                  <Link to={`/p/${p.site}/${p.service}/${p.creatorId}/${p.postId}`}>
                    {SITE_LABELS[p.site]}: {p.title || `post ${p.postId}`}
                  </Link>
                  {p.creatorName && <span className="muted">{p.creatorName}</span>}
                  <span className="muted">{p.files} file{p.files === 1 ? "" : "s"}</span>
                </div>
                <div className="small muted">
                  {p.resolvedAt
                    ? `Full files since ${formatDate(p.resolvedAt)}`
                    : p.sameAs
                      ? `Same preview files as ${SITE_LABELS[p.sameAs]}'s copy`
                      : `${SITE_LABELS[p.site]} says previews only${p.state ? ` (${p.state})` : ""}`}
                  {" · "}noticed {formatDate(p.firstSeen)}
                  {!p.resolvedAt && !p.sameAs && ` · last read ${formatDate(p.checkedAt)}`}
                </div>
              </div>
            ))}
          </div>
        </details>
      )}
    </section>
  );
}
