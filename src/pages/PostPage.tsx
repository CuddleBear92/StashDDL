import { useEffect, useMemo, useState } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useMutation, useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, ref } from "../lib/api";
import { isSiteId, siteUrl, useSite } from "../lib/site";
import { formatBytes, formatDate, formatDuration, localSrc } from "../lib/media";
import { useTauriEvent } from "../lib/events";
import { sanitizePostHtml } from "../lib/sanitize";
import { Thumb } from "../components/Thumb";
import { MediaViewer, type ViewerItem } from "../components/MediaViewer";
import { notify } from "../components/Toasts";

export function PostPage() {
  const params = useParams();
  const site = isSiteId(params.site) ? params.site : "kemono";
  const { service = "", creatorId = "", postId = "" } = params;
  const r = ref(site, service, creatorId);
  const info = useSite(site);
  const nav = useNavigate();
  const [viewing, setViewing] = useState<number | null>(null);

  // Backspace leaves the post: back to wherever the user came from (usually
  // the creator page), or to the creator page when opened directly.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Backspace" || e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName))) return;
      e.preventDefault();
      if (viewing != null) {
        setViewing(null);
        return;
      }
      const idx = (window.history.state as { idx?: number } | null)?.idx ?? 0;
      if (idx > 0) nav(-1);
      else nav(`/c/${site}/${service}/${encodeURIComponent(creatorId)}`);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [viewing, nav, site, service, creatorId]);

  const post = useQuery({ queryKey: ["post", site, service, creatorId, postId], queryFn: () => api.post(r, postId) });
  const states = useQuery({
    queryKey: ["postStates", site, service, creatorId, "single", postId],
    queryFn: () => api.postStates(r, [postId]),
  });
  const local = useQuery({
    queryKey: ["localFiles", site, service, creatorId, postId],
    queryFn: () => api.localFiles(r, postId),
  });
  // Pick up files as soon as their downloads finish.
  useTauriEvent("download-status", () => {
    local.refetch();
    states.refetch();
  });
  const dl = useMutation({
    mutationFn: () => api.downloadPost(r, postId),
    onSuccess: (n) => {
      notify(n > 0 ? `Queued ${n} files` : "Already queued or downloaded");
      states.refetch();
    },
    onError: (e) => notify(String(e), "err"),
  });

  const p = post.data;
  const html = useMemo(
    () => (p?.html ? sanitizePostHtml(p.html, info?.baseUrl ?? "") : null),
    [p?.html, info?.baseUrl],
  );
  const st = states.data?.[0];
  const localByUrl = useMemo(() => new Map((local.data ?? []).map((l) => [l.url, l])), [local.data]);
  const items: ViewerItem[] = (p?.files ?? []).map((f) => {
    const l = localByUrl.get(f.url);
    return l
      ? { src: localSrc(l.id), name: f.name, kind: f.kind, thumbhash: f.thumbhash, localId: l.id, dest: l.dest }
      : { src: f.url, name: f.name, kind: f.kind, thumbhash: f.thumbhash };
  });
  const postLink = (id: string) => `/p/${site}/${service}/${encodeURIComponent(creatorId)}/${encodeURIComponent(id)}`;

  return (
    <div className="page post-page">
      <div className="crumbs">
        <Link to={`/c/${site}/${service}/${encodeURIComponent(creatorId)}`}>← {p?.creatorName ?? creatorId}</Link>
        <div className="row gap">
          {/* The API's "prev" is the newer post. */}
          <button className="btn ghost" disabled={!p?.prevId} onClick={() => p?.prevId && nav(postLink(p.prevId))}>
            ‹ Newer
          </button>
          <button className="btn ghost" disabled={!p?.nextId} onClick={() => p?.nextId && nav(postLink(p.nextId))}>
            Older ›
          </button>
        </div>
      </div>
      {post.isLoading && <div className="muted pad"><span className="spinner" /> Loading…</div>}
      {post.isError && <div className="error">{String(post.error)}</div>}
      {p && (
        <>
          <header className="page-head">
            <h1>{p.title || `Post ${p.id}`}</h1>
            <div className="muted">
              {formatDate(p.published)} · {p.files.length} files
              {st && (
                <>
                  {" "}· <span className={st.done === st.total ? "ok" : ""}>{st.done}/{st.total} saved</span>
                </>
              )}
            </div>
            <div className="row gap">
              <button className="btn primary" onClick={() => dl.mutate()} disabled={dl.isPending || !p.files.length}>
                ⤓ Download post
              </button>
              <button
                className="btn ghost"
                onClick={() => openUrl(siteUrl(info, `/${service}/user/${creatorId}/post/${postId}`))}
              >
                Open on site ↗
              </button>
            </div>
          </header>

          {p.files.length > 0 && (
            <div className="gallery">
              {p.files.map((f, i) => (
                <button key={f.url} className={`gallery-item kind-${f.kind}`} onClick={() => setViewing(i)}>
                  <Thumb
                    url={f.thumbUrl}
                    thumbhash={f.thumbhash}
                    fallback={<span className="file-icon">{f.kind === "video" ? "▶" : f.kind === "audio" ? "♪" : "📄"}</span>}
                  />
                  {localByUrl.has(f.url) && <span className="badge ok local-badge">✓ local</span>}
                  <div className="gallery-caption">
                    <span className="ellipsis" title={f.name}>{f.name}</span>
                    <span className="muted small">
                      {[formatDuration(f.durationMs), f.size ? formatBytes(f.size) : null, f.width && `${f.width}×${f.height}`]
                        .filter(Boolean)
                        .join(" · ")}
                    </span>
                  </div>
                </button>
              ))}
            </div>
          )}

          {html ? (
            <article
              className="post-body"
              dangerouslySetInnerHTML={{ __html: html }}
              onClick={(e) => {
                const a = (e.target as HTMLElement).closest("a");
                if (a?.href) {
                  e.preventDefault();
                  openUrl(a.href);
                }
              }}
            />
          ) : (
            p.text && <article className="post-body pre">{p.text}</article>
          )}
          {p.tags.length > 0 && (
            <div className="tags">
              {p.tags.map((t) => (
                <span key={t} className="badge">
                  #{t}
                </span>
              ))}
            </div>
          )}
        </>
      )}
      {p && viewing != null && (
        <MediaViewer items={items} index={viewing} onIndex={setViewing} onClose={() => setViewing(null)} />
      )}
    </div>
  );
}
