import { Link } from "react-router-dom";
import { useLinkState } from "../lib/nav";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ref, type BlacklistEntry } from "../lib/api";
import { postPath } from "../lib/site";
import { notify } from "../components/Toasts";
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
  const blocks = useQuery({ queryKey: ["blocks"], queryFn: api.blocks });
  const refreshBlocks = () => qc.invalidateQueries({ queryKey: ["blocks"] });
  const allow = (f: () => Promise<void>, what: string) => () =>
    f()
      .then(() => notify(`${what} can be downloaded again`))
      .catch((e) => notify(String(e), "err"))
      .finally(refreshBlocks);
  const allFiles = blocks.data?.files ?? [];
  const files = allFiles.filter((f) => f.source !== "rule");
  const ruleFiles = allFiles.filter((f) => f.source === "rule");
  const posts = blocks.data?.posts ?? [];
  return (
    <div className="page">
      <header className="page-head">
        <h1>Blacklist</h1>
        <p className="muted">
          Blacklisted creators are hidden from creator search and post feeds and can't be followed. Right-click a creator
          anywhere to add them. Files you already downloaded are kept.
        </p>
      </header>
      <h2>Creators</h2>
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

      <h2>Posts</h2>
      <p className="muted small">Never downloaded, on any mirror site. Right-click a post to add it.</p>
      {posts.length === 0 && <div className="empty">No blocked posts.</div>}
      <table className="table">
        <tbody>
          {posts.map((p) => (
            <tr key={`${p.service}:${p.postId}`}>
              <td>
                <Link to={postPath(p.site, p.service, p.creatorId, p.postId)} state={linkState}>
                  {p.title || p.postId}
                </Link>
                <div className="muted small">
                  {p.site} · {p.service}
                </div>
              </td>
              <td className="muted small">added {formatRelative(p.addedAt)}</td>
              <td>
                <div className="cell-actions">
                  <button className="btn small" onClick={allow(() => api.unblockPost(p.service, p.postId), p.title || "The post")}>
                    Remove
                  </button>
                </div>
              </td>
            </tr>
          ))}
        </tbody>
      </table>

      <h2>Files</h2>
      <p className="muted small">
        Never downloaded, in any post on any site (matched by hash). Right-click a file on a post page to add it.
      </p>
      {files.length === 0 && <div className="empty">No blocked files.</div>}
      <table className="table">
        <tbody>
          {files.map((f) => (
            <tr key={f.sha256}>
              <td>
                {f.site && f.service && f.creatorId && f.postId ? (
                  <Link to={postPath(f.site, f.service, f.creatorId, f.postId)} state={linkState}>
                    {f.name || f.sha256}
                  </Link>
                ) : (
                  f.name || f.sha256
                )}
                <div className="muted small mono ellipsis" title={f.sha256}>
                  {f.source.startsWith("hydrus:") ? `deleted in ${f.source.slice(7)} · ` : f.source === "booru" ? "blacklisted booru post · " : ""}
                  {f.sha256}
                </div>
              </td>
              <td className="muted small">added {formatRelative(f.addedAt)}</td>
              <td>
                <div className="cell-actions">
                  <button className="btn small" onClick={allow(() => api.unblockFile(f.sha256), f.name || "The file")}>
                    Remove
                  </button>
                </div>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {ruleFiles.length > 0 && (
        <details style={{ marginTop: 12 }}>
          <summary className="muted small">
            {ruleFiles.length.toLocaleString()} file{ruleFiles.length === 1 ? "" : "s"} skipped by creators' file rules
          </summary>
          <p className="muted small">
            Kept in step with the rules: change a creator's rules to take them off. Copies on other creators' pages and
            boorus aren't downloaded.
          </p>
          <table className="table">
            <tbody>
              {ruleFiles.map((f) => (
                <tr key={f.sha256}>
                  <td>
                    {f.site && f.service && f.creatorId && f.postId ? (
                      <Link to={postPath(f.site, f.service, f.creatorId, f.postId)} state={linkState}>
                        {f.name || f.sha256}
                      </Link>
                    ) : (
                      f.name || f.sha256
                    )}
                    <div className="muted small mono ellipsis" title={f.sha256}>
                      {f.sha256}
                    </div>
                  </td>
                  <td className="muted small">added {formatRelative(f.addedAt)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </details>
      )}
    </div>
  );
}
