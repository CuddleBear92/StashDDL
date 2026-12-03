import { useEffect, useMemo, useState } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useMutation, useQuery } from "@tanstack/react-query";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, externalHost, isArchiveName, isDm, ref, type LocalFile } from "../lib/api";
import { isSiteId, postPath, siteUrl, useSite } from "../lib/site";
import { formatBytes, formatDate, formatDuration, localSrc } from "../lib/media";
import { useTauriEvent } from "../lib/events";
import { sanitizePostHtml } from "../lib/sanitize";
import { Thumb } from "../components/Thumb";
import { MediaViewer, type ViewerItem } from "../components/MediaViewer";
import { PostBody } from "../components/PostBody";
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
      notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"}` : "Nothing to download: everything is on disk or already in the queue");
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
  // Match by URL, or by content hash when the site's URLs changed since.
  const localByUrl = useMemo(() => {
    // Full quality first; a lower-quality stand-in only where the original is missing.
    const all = local.data ?? [];
    const full = all.filter((l) => !l.quality);
    const byHash = new Map(full.filter((l) => l.sha256).map((l) => [l.sha256!.toLowerCase(), l]));
    const m = new Map(full.map((l) => [l.url, l]));
    for (const f of post.data?.files ?? []) {
      const h = f.sha256?.toLowerCase();
      if (!m.has(f.url) && h && byHash.has(h)) m.set(f.url, byHash.get(h)!);
    }
    for (const l of all.filter((l) => l.quality && l.originalUrl)) {
      if (!m.has(l.originalUrl!)) m.set(l.originalUrl!, l);
    }
    return m;
  }, [local.data, post.data?.files]);
  const items: ViewerItem[] = (p?.files ?? []).map((f) => {
    const l = localByUrl.get(f.url);
    return l
      ? { src: localSrc(l.id), name: l.quality ? l.name : f.name, kind: f.kind, thumbhash: f.thumbhash, localId: l.id, dest: l.dest, quality: l.quality }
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
            <h1>
              {isDm(p.id) && <span className="badge accent dm-badge">DM</span>}
              {p.title || (isDm(p.id) ? p.text.split("\n")[0].slice(0, 80) || "Direct message" : `Post ${p.id}`)}
            </h1>
            <div className="muted">
              {formatDate(p.published)} · {p.files.length} files
              {st && (
                <>
                  {" "}·{" "}
                  {st.state === "complete" ? (
                    <span className="ok">all files downloaded</span>
                  ) : st.state === "lowq" ? (
                    <span className="warn-text">
                      all files saved, {st.lowq} only in lower quality (the original couldn't be downloaded)
                    </span>
                  ) : (
                    <span className={st.done ? "warn-text" : ""}>
                      {st.done}/{st.total} downloaded{st.queued ? ` · ${st.queued} in the queue` : ""}
                      {st.failed ? ` · ${st.failed} failed` : ""}
                    </span>
                  )}
                </>
              )}
            </div>
            <div className="row gap">
              <button
                className={`btn ${st?.state === "complete" ? "" : "primary"}`}
                onClick={() => dl.mutate()}
                disabled={dl.isPending || !p.files.length || st?.state === "complete"}
              >
                {st?.state === "complete"
                  ? "✓ Downloaded"
                  : st?.state === "lowq"
                    ? "⤓ Try the original quality again"
                    : st?.state === "partial"
                    ? `⤓ Download the ${st.total - st.done} missing file${st.total - st.done === 1 ? "" : "s"}`
                    : "⤓ Download post"}
              </button>
              <button
                className="btn ghost"
                onClick={() => openUrl(siteUrl(info, postPath(site, service, creatorId, postId)))}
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
                  {externalHost(f.url) && (
                    <span className="badge accent host-badge" title={`Linked from the post, hosted on ${externalHost(f.url)}`}>
                      {externalHost(f.url)}
                    </span>
                  )}
                  {localByUrl.has(f.url) &&
                    (localByUrl.get(f.url)!.quality ? (
                      <span className="badge warn local-badge" title="Only a lower-quality version could be downloaded">
                        LQ {localByUrl.get(f.url)!.quality}
                      </span>
                    ) : (
                      <span className="badge ok local-badge">✓ local</span>
                    ))}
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

          {(p.passwords?.length ?? 0) > 0 && (
            <div className="card passwords">
              {p.passwords!.map((pw) => (
                <div key={pw} className="row gap">
                  <span>🔑 Password:</span>
                  <code>{pw}</code>
                  <button
                    className="btn small"
                    onClick={() => navigator.clipboard.writeText(pw).then(() => notify("Password copied"))}
                  >
                    Copy
                  </button>
                </div>
              ))}
            </div>
          )}
          <Archives files={(local.data ?? []).filter((l) => isArchiveName(l.name))} />

          <PostBody html={html} text={p.text} site={site} creatorId={creatorId} />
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

/** Downloaded archives of a post, with Extract (using the post's passwords). */
function Archives({ files }: { files: LocalFile[] }) {
  const [busy, setBusy] = useState<number | null>(null);
  const [done, setDone] = useState<Record<number, string>>({});
  if (!files.length) return null;
  const run = async (f: LocalFile, password?: string) => {
    setBusy(f.id);
    try {
      const r = await api.extractArchive(f.id, password);
      if (r.status === "done") {
        setDone((d) => ({ ...d, [f.id]: r.dest }));
        notify(`Extracted ${r.files} files${r.password ? " (password from the post)" : ""}`);
      } else {
        const pw = window.prompt(
          r.tried
            ? `None of the ${r.tried} password(s) in the post opened ${f.name}. Enter the password:`
            : `${f.name} is password-protected. Enter the password:`,
        );
        if (pw) await run(f, pw);
      }
    } catch (e) {
      notify(String(e), "err");
    } finally {
      setBusy(null);
    }
  };
  return (
    <div className="card archives">
      <h3>Archives</h3>
      {files.map((f) => (
        <div key={f.id} className="row between gap archive-row">
          <span className="ellipsis" title={f.dest}>
            📦 {f.name} {f.size ? <span className="muted small">· {formatBytes(f.size)}</span> : null}
          </span>
          <span className="row gap">
            {done[f.id] && (
              <button className="btn small ghost" onClick={() => revealItemInDir(done[f.id])}>
                Show folder
              </button>
            )}
            <button className="btn small" disabled={busy !== null} onClick={() => run(f)}>
              {busy === f.id ? (
                <>
                  <span className="spinner" /> Extracting…
                </>
              ) : (
                "Extract"
              )}
            </button>
          </span>
        </div>
      ))}
    </div>
  );
}
