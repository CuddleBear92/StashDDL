import { useState } from "react";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, externalHost, type LocalFile, type Revision, type SiteId } from "../lib/api";
import { formatBytes, formatDate } from "../lib/media";
import { sanitizePostHtml } from "../lib/sanitize";
import { PostBody } from "./PostBody";
import { notify } from "./Toasts";

/**
 * What earlier versions of the post had that the current one doesn't:
 * files, links, passwords, a different title or text. Their files can be
 * downloaded into the post folder's "Earlier versions".
 */
export function EarlierVersions({
  revisions,
  site,
  service,
  creatorId,
  postId,
  baseUrl,
  showVideos,
  local,
}: {
  revisions: Revision[];
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  baseUrl: string;
  showVideos: boolean;
  local: LocalFile[];
}) {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState<string | null>(null);
  if (!revisions.length) return null;
  const files = revisions.reduce((n, r) => n + r.files.length, 0);
  const download = async (id: string | null) => {
    try {
      const n = await api.downloadRevision({ siteId: site, service, creatorId }, postId, id);
      notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"} from earlier versions` : "Nothing to download: already on disk or in the queue");
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const summary = [
    files && `${files} file${files === 1 ? "" : "s"}`,
    revisions.some((r) => r.links.length) && "links",
    revisions.some((r) => r.passwords.length) && "passwords",
    revisions.some((r) => r.text || r.title) && "text",
  ]
    .filter(Boolean)
    .join(", ");
  return (
    <div className="card earlier-versions">
      <div className="row between wrap gap">
        <button className="link-btn" onClick={() => setOpen(!open)}>
          {open ? "▾" : "▸"} <b>Earlier versions ({revisions.length})</b>{" "}
          <span className="muted small">only in an earlier version: {summary}</span>
        </button>
        {files > 0 && (
          <button className="btn small" onClick={() => download(null)} title="Into the post folder's “Earlier versions” folder">
            Download their files
          </button>
        )}
      </div>
      {open &&
        revisions.map((r) => {
          const when = r.edited || r.added;
          const local_ = r.id.startsWith("local-");
          return (
            <div key={r.id} className="revision">
              <div className="row between wrap gap">
                <span>
                  <b>{formatDate(when)}</b>{" "}
                  <span className="muted small">
                    {local_ ? "as cached by The Argonaut before the post changed" : `revision ${r.id}`}
                  </span>
                </span>
                {r.files.length > 0 && (
                  <button className="btn small" onClick={() => download(r.id)}>
                    Download these files
                  </button>
                )}
              </div>
              {r.title && (
                <div className="small">
                  <span className="muted">Title:</span> {r.title}
                </div>
              )}
              {r.files.length > 0 && (
                <ul className="revision-files small">
                  {r.files.map((f) => {
                    const l = local.find((x) => x.url === f.url);
                    const host = externalHost(f.url);
                    return (
                      <li key={f.url}>
                        {l ? (
                          <button className="link-btn" onClick={() => api.openLocalFile(l.id).catch((e) => notify(String(e), "err"))} title={l.dest}>
                            {f.name}
                          </button>
                        ) : (
                          <span>{f.name}</span>
                        )}
                        {f.size != null && <span className="muted"> · {formatBytes(f.size)}</span>}
                        {host && <span className="muted"> · {host}</span>}
                        {l && <span className="badge ok"> on disk</span>}
                        {l?.dest && <button className="link-btn small" onClick={() => revealItemInDir(l.dest).catch((e) => notify(String(e), "err"))}>Show in folder</button>}
                      </li>
                    );
                  })}
                </ul>
              )}
              {r.links.length > 0 && (
                <ul className="revision-files small">
                  {r.links.map((u) => (
                    <li key={u}>
                      <span className="muted">Link: </span>
                      <button className="link-btn" onClick={() => openUrl(u)}>
                        {u}
                      </button>
                    </li>
                  ))}
                </ul>
              )}
              {r.passwords.length > 0 && (
                <div className="row gap wrap small">
                  <span className="muted">Passwords:</span>
                  {r.passwords.map((pw) => (
                    <button
                      key={pw}
                      className="chip"
                      title="Copy"
                      onClick={() => navigator.clipboard.writeText(pw).then(() => notify("Password copied"))}
                    >
                      🔑 {pw}
                    </button>
                  ))}
                </div>
              )}
              {r.text != null && (
                <>
                  <button className="link-btn small" onClick={() => setText(text === r.id ? null : r.id)}>
                    {text === r.id ? "▾ Hide its text" : "▸ Show its text"}
                  </button>
                  {text === r.id && (
                    <div className="revision-text">
                      <PostBody
                        html={r.html ? sanitizePostHtml(r.html, baseUrl, showVideos) : null}
                        text={r.text}
                        site={site}
                        creatorId={creatorId}
                      />
                    </div>
                  )}
                </>
              )}
            </div>
          );
        })}
    </div>
  );
}
