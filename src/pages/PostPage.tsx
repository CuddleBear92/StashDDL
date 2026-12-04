import { useEffect, useMemo, useState } from "react";
import { ask } from "../lib/ask";
import { ArchiveGlyph, FileIcon } from "../components/FileIcon";
import { SITE_LABELS } from "../lib/site";
import { Link, useLocation, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { useBackspace } from "../lib/useBackspace";
import { useGoUp } from "../lib/nav";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, externalHost, isArchiveName, isDm, ref, isTextOnly, type LocalFile, type MediaFile, type PostNav } from "../lib/api";
import { isSiteId, postPath, siteUrl, useSite } from "../lib/site";
import { formatBytes, formatDate, formatDuration, localSrc } from "../lib/media";
import { useTauriEvent } from "../lib/events";
import { sanitizePostHtml } from "../lib/sanitize";
import { Thumb } from "../components/Thumb";
import { FeatureMedia } from "../components/FeatureMedia";
import { MediaViewer, type ViewerItem } from "../components/MediaViewer";
import { PostBody } from "../components/PostBody";
import { notify } from "../components/Toasts";


/** The skip reason the backend gives files the user deleted by hand. */
const DELETED = "deleted by you";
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
  // Backspace goes up to where the post was opened from (with its filters
  // and scroll position), or to the creator page. The creator link does
  // the same when the post was opened from that creator's page, and opens
  // the creator page fresh otherwise.
  const creatorPath = `/c/${site}/${service}/${encodeURIComponent(creatorId)}`;
  const goUp = useGoUp();
  useBackspace(() => {
    if (viewing != null) setViewing(null);
    else goUp(creatorPath);
  });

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
  // After a file was deleted or allowed again: its file, the post's skip
  // list and download state all change.
  const refreshFiles = () => {
    local.refetch();
    states.refetch();
    post.refetch();
  };
  const restore = async (url: string, name: string) => {
    try {
      await api.undeleteFile(site, service, creatorId, postId, url);
      notify(`${name} can be downloaded again`);
      refreshFiles();
    } catch (e) {
      notify(String(e), "err");
    }
  };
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
  // Files that won't be downloaded (even if already on disk): Prev/Next in the
  // viewer pass over them; clicking one still opens it.
  const skippedUrls = new Set((p?.skipped ?? []).map((x) => x.url));
  const items: ViewerItem[] = (p?.files ?? []).map((f) => {
    const l = localByUrl.get(f.url);
    return l
      ? { src: localSrc(l.id), name: l.quality ? l.name : f.name, kind: f.kind, thumbhash: f.thumbhash, localId: l.id, dest: l.dest, quality: l.quality, skipped: skippedUrls.has(f.url) }
      : { src: f.url, name: f.name, kind: f.kind, thumbhash: f.thumbhash, skipped: skippedUrls.has(f.url) };
  });
  const viewable = items.map((it, i) => (it.skipped ? -1 : i)).filter((i) => i >= 0);
  // What can show a file's picture without a thumbnail: the downloaded
  // copy, or the file itself where the host serves it directly (not MEGA
  // or Google Drive, whose links are pages or encrypted).
  const previewSrc = (f: MediaFile): string | null => {
    const l = localByUrl.get(f.url);
    if (l) return localSrc(l.id);
    const host = externalHost(f.url);
    return !host || host === "catbox" ? f.url : null;
  };
  // A post of one to three pictures or videos shows them large instead of
  // as a grid of small thumbnails.
  const skipped = useMemo(() => new Map((p?.skipped ?? []).map((x) => [x.url, x.reason])), [p]);
  const isDeleted = (url: string) => skipped.get(url) === DELETED;
  const skipBadge = (url: string) =>
    skipped.has(url) && !localByUrl.has(url) ? (
      <span className="badge skip-badge local-badge" title={skipped.get(url)}>
        {isDeleted(url) ? "Deleted" : "Skipped"}
      </span>
    ) : null;
  const featured = !!p && p.files.length > 0 && p.files.length <= 3 && p.files.every((f) => f.kind === "image" || f.kind === "video");
  const postLink = (id: string) => `/p/${site}/${service}/${encodeURIComponent(creatorId)}/${encodeURIComponent(id)}`;
  // Newer/older posts: from the list the creator page showed (its search
  // and filters) when it passed one, else the site's own order.
  const location = useLocation();
  const postNav = (location.state as { postNav?: PostNav } | null)?.postNav;
  const listIdx = postNav?.ids ? postNav.ids.indexOf(postId) : -1;
  const inList = listIdx >= 0;
  const newerId = inList ? (postNav!.ids![listIdx - 1] ?? null) : (p?.prevId ?? null);
  const olderId = inList ? (postNav!.ids![listIdx + 1] ?? null) : (p?.nextId ?? null);
  // Moving between posts replaces this history entry, so Backspace still
  // goes straight back to the creator page. `view` opens the viewer on the
  // new post, at the end it was entered from.
  const goPost = (id: string, dir: "newer" | "older", view = false) =>
    nav(`${postLink(id)}?dir=${dir}${view ? "&view=1" : ""}`, { replace: true, state: location.state });
  // A new post starts with the viewer closed unless asked to open it
  // (declared first so the opening below wins).
  useEffect(() => setViewing(null), [postId]);
  const [sp, setSp] = useSearchParams();
  const dir = sp.get("dir") as "newer" | "older" | null;
  const openViewer = sp.get("view") === "1";
  useEffect(() => {
    if (!dir || !p || p.id !== postId) return;
    // Keep going past posts with nothing to view (in the viewer), and past
    // text-only posts when the creator page hides them.
    const skip = (openViewer && viewable.length === 0) || (!inList && !!postNav?.skipText && isTextOnly(p));
    const onward = dir === "newer" ? newerId : olderId;
    if (skip && onward) {
      goPost(onward, dir, openViewer);
      return;
    }
    if (openViewer && viewable.length) setViewing(dir === "newer" ? viewable[viewable.length - 1] : viewable[0]);
    setSp({}, { replace: true, state: location.state });
  }, [dir, openViewer, p, postId, viewable.length]);
  // ←/→ move between posts here too, as they do in the viewer.
  useEffect(() => {
    if (viewing != null) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.altKey || e.ctrlKey || e.metaKey || e.defaultPrevented) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName))) return;
      if (e.key === "ArrowLeft" && newerId) goPost(newerId, "newer");
      else if (e.key === "ArrowRight" && olderId) goPost(olderId, "older");
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  // While viewing, fetch the neighbouring posts so moving on is instant.
  const qc = useQueryClient();
  useEffect(() => {
    if (viewing == null || !p) return;
    for (const id of [newerId, olderId]) {
      if (id) qc.prefetchQuery({ queryKey: ["post", site, service, creatorId, id], queryFn: () => api.post(r, id) });
    }
  }, [viewing != null, newerId, olderId]);

  return (
    <div className="page post-page">
      <div className="crumbs">
        <Link
          to={creatorPath}
          onClick={(e) => {
            if (e.ctrlKey || e.metaKey || e.shiftKey) return;
            e.preventDefault();
            goUp(creatorPath, (from) => from.split("?")[0] === creatorPath);
          }}
        >
          ← {p?.creatorName ?? creatorId}
        </Link>
        <div className="row gap">
          {/* The API's "prev" is the newer post. */}
          <button className="btn ghost" disabled={!newerId} onClick={() => newerId && goPost(newerId, "newer")}>
            ‹ Newer
          </button>
          <button className="btn ghost" disabled={!olderId} onClick={() => olderId && goPost(olderId, "older")}>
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
              {skipped.size > 0 && (
                <span title={[...skipped.values()].join("\n")}> ({skipped.size} skipped)</span>
              )}
              {st && (
                <>
                  {" "}·{" "}
                  {st.state === "complete" ? (
                    <span className="ok">all files downloaded{st.via ? ` from ${SITE_LABELS[st.via]}` : ""}</span>
                  ) : st.state === "lowq" ? (
                    <span className="warn-text">
                      all files saved, {st.lowq} only in lower quality (the original couldn't be downloaded)
                    </span>
                  ) : (
                    <span className={st.done ? "warn-text" : ""}>
                      {st.done}/{st.total} downloaded{st.via ? ` from ${SITE_LABELS[st.via]}` : ""}{st.queued ? ` · ${st.queued} in the queue` : ""}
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
              {local.data && local.data.length > 0 && (
                <button className="btn ghost" title={local.data[0].dest} onClick={() => api.openLocalFolder(local.data![0].id)}>
                  Open folder
                </button>
              )}
            </div>
          </header>

          {featured && (
            <div className="feature">
              {p.files.map((f, i) => (
                <button
                  key={f.url}
                  className={`feature-item kind-${f.kind}${skipped.has(f.url) ? " skipped" : ""}`}
                  onClick={() => setViewing(i)}
                  title={f.name}
                >
                  <FeaturedFile f={f} src={previewSrc(f)}>
                    {localByUrl.has(f.url) && <span className="badge ok local-badge">✓ local</span>}
                    {skipBadge(f.url)}
                    {isDeleted(f.url) && !localByUrl.has(f.url) && (
                      <span
                        role="button"
                        className="badge restore-overlay"
                        title="Let post and bulk downloads fetch this file again"
                        onClick={(e) => {
                          e.stopPropagation();
                          void restore(f.url, f.name);
                        }}
                      >
                        Allow download again
                      </span>
                    )}
                  </FeaturedFile>
                </button>
              ))}
            </div>
          )}

          {p.files.length > 0 && !featured && (
            <div className="gallery">
              {p.files.map((f, i) => (
                <button
                  key={f.url}
                  className={`gallery-item kind-${f.kind}${skipped.has(f.url) ? " skipped" : ""}`}
                  onClick={() => setViewing(i)}
                  title={skipped.get(f.url)}
                >
                  <FileThumb f={f} src={previewSrc(f)} />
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
                  {skipBadge(f.url)}
                  <div className="gallery-caption">
                    <span className="ellipsis" title={f.name}>{f.name}</span>
                    {isDeleted(f.url) && !localByUrl.has(f.url) && (
                      <span
                        role="button"
                        className="restore-link small"
                        title="Let post and bulk downloads fetch this file again"
                        onClick={(e) => {
                          e.stopPropagation();
                          void restore(f.url, f.name);
                        }}
                      >
                        Allow download again
                      </span>
                    )}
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
          <Archives files={(local.data ?? []).filter((l) => isArchiveName(l.name))} onDeleted={refreshFiles} />

          <PostBody html={html} text={p.text} site={site} creatorId={creatorId} />
          {p.tags.length > 0 && (
            <div className="tags">
              {p.tags.map((t) => (
                <Link
                  key={t}
                  className="badge tag-link"
                  title={`${p.creatorName ?? "This creator"}'s posts tagged “${t}”`}
                  to={`/c/${site}/${service}/${encodeURIComponent(creatorId)}?tag=${encodeURIComponent(t)}`}
                >
                  #{t}
                </Link>
              ))}
            </div>
          )}
        </>
      )}
      {p && viewing != null && (
        <MediaViewer
          items={items}
          index={viewing}
          onIndex={setViewing}
          onClose={() => setViewing(null)}
          onPrevPost={newerId ? () => goPost(newerId, "newer", true) : undefined}
          onNextPost={olderId ? () => goPost(olderId, "older", true) : undefined}
          onDeleted={refreshFiles}
        />
      )}
    </div>
  );
}

/** A file of a featured (few-file) post, shown large. */
function FeaturedFile({ f, src, children }: { f: MediaFile; src: string | null; children?: React.ReactNode }) {
  const picture = useHostPicture(f, src);
  return (
    <FeatureMedia
      full={f.kind === "image" ? src : null}
      videoSrc={f.kind === "video" && !f.thumbUrl ? src : null}
      thumb={f.thumbUrl ?? picture}
      thumbhash={f.thumbhash}
      width={f.width}
      height={f.height}
      video={f.kind === "video"}
    >
      {children}
    </FeatureMedia>
  );
}

/** The picture a file host keeps for a file (MEGA, RedGifs), for files with no
 * thumbnail on the site and no copy on disk yet. */
function useHostPicture(f: MediaFile, src: string | null): string | null {
  const want = !f.thumbUrl && !src && ["MEGA", "RedGifs"].includes(externalHost(f.url) ?? "") && (f.kind === "image" || f.kind === "video");
  const q = useQuery({
    queryKey: ["hostPicture", f.url],
    queryFn: () => api.externalPicture(f.url),
    enabled: want,
    staleTime: Infinity,
    retry: false,
  });
  return want ? (q.data ?? null) : null;
}

/** A gallery tile's picture: the site's thumbnail, else the file itself
 * (a video shows a frame from near its start). */
function FileThumb({ f, src }: { f: MediaFile; src: string | null }) {
  const icon = <FileIcon name={f.name} kind={f.kind} />;
  const picture = useHostPicture(f, src);
  if (f.thumbUrl) return <Thumb url={f.thumbUrl} thumbhash={f.thumbhash} fallback={icon} />;
  if (picture) return <Thumb url={picture} direct thumbhash={f.thumbhash} fallback={icon} />;
  if (src && f.kind === "image") return <Thumb url={src} direct thumbhash={f.thumbhash} fallback={icon} />;
  if (src && f.kind === "video")
    return (
      <div className="thumb">
        <video src={`${src}#t=1`} preload="metadata" muted playsInline />
      </div>
    );
  return <Thumb url={null} thumbhash={f.thumbhash} fallback={icon} />;
}

/** Downloaded archives of a post, with Extract (using the post's passwords). */
function Archives({ files, onDeleted }: { files: LocalFile[]; onDeleted: () => void }) {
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
            <span className="archive-glyph">
              <ArchiveGlyph />
            </span>{" "}
            {f.name} {f.size ? <span className="muted small">· {formatBytes(f.size)}</span> : null}
          </span>
          <span className="row gap">
            <button
              className="btn small ghost danger-text"
              title="Delete from disk and never download it again"
              disabled={busy !== null}
              onClick={async () => {
                if (!(await ask(`Delete “${f.name}” from disk?\n\nIt won't be downloaded again by post or bulk downloads.`))) return;
                try {
                  await api.deleteLibraryFile(f.id);
                  notify(`Deleted ${f.name}`);
                  onDeleted();
                } catch (e) {
                  notify(String(e), "err");
                }
              }}
            >
              Delete
            </button>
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
