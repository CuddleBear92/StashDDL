import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, externalHost, type MediaKind, type SiteId } from "../lib/api";
import { SITE_LABELS } from "../lib/site";
import { Thumb } from "./Thumb";
import { notify } from "./Toasts";
import { ask } from "../lib/ask";
import { remote } from "../lib/media";
import { holdLoopVideos } from "./LoopVideo";
import { FileDetailRows, detailsFor, useFileDetails, type DetailsFile, type PostKey } from "./FileDetails";
import { usePersistent } from "../lib/usePersistent";

export interface ViewerItem {
  /** What the player loads: a media:// URL for local files, else the remote URL. */
  src: string;
  name: string;
  kind: MediaKind;
  thumbhash?: string | null;
  /** Set when the file is on disk (download id). */
  localId?: number;
  dest?: string;
  /** Lower-quality stand-in, e.g. "720p". */
  quality?: string | null;
  /** Skipped by downloads (filter, lower resolution, …): Prev/Next pass over it. */
  skipped?: boolean;
  /** Hydrus has the file; hydrusOnly: only Hydrus has it. */
  inHydrus?: boolean;
  hydrusOnly?: boolean;
  /** Only Hydrus has it and it can't be read now: shown from the site instead. */
  unreachable?: boolean;
  /** Lower-quality streams of a remote file, best first (cum.st variants). */
  alternates?: { url: string; label: string }[];
  /** One of two versions of a file (file rules' twins): the labels, and
   * which one this is. V switches to the other. */
  version?: { labels: [string, string]; showingOther: boolean };
  /** The post it's in (a remote file): another site's copy is used if it won't load. */
  origin?: { site: SiteId; service: string; creatorId: string; postId: string; sha256?: string | null };
  /** For the details panel (I): the post and the file as the page knows it. */
  details?: { post: PostKey; file: DetailsFile };
}

interface Props {
  items: ViewerItem[];
  index: number;
  onIndex: (i: number) => void;
  onClose: () => void;
  /** Past the first file: the previous (newer) post, opened at its last file. */
  onPrevPost?: () => void;
  /** Past the last file: the next (older) post, opened at its first file. */
  onNextPost?: () => void;
  /** After a downloaded file was deleted from disk here. */
  onDeleted?: (item: ViewerItem) => void;
  /** The next (older) post's first files, loaded ahead near the end. */
  upcoming?: ViewerItem[];
  /** Show the other version of the file at this index (V). */
  onOtherVersion?: (index: number) => void;
}

/** Files loaded ahead of the one shown: pictures and videos. */
const AHEAD = 3;
const BEHIND = 1;

/** What can be loaded ahead: pictures on disk, and pictures and videos the
 * site serves directly (not host pages such as MEGA or RedGifs links).
 * Videos on disk start at once anyway. */
function preloadable(it: ViewerItem): boolean {
  if (it.kind !== "image" && it.kind !== "video") return false;
  if (it.localId != null) return it.kind === "image";
  const host = externalHost(it.src);
  return !host || host === "catbox";
}

/**
 * Full screen for the viewer: the app window goes full screen and the
 * viewer (which covers the window) fills it. Unlike a video's own full
 * screen, this lasts while moving to the next file or post, and the arrow
 * keys keep working. Kept outside the component, which is remounted when
 * the viewer runs on into another post.
 */
let fullscreen = false;
async function setFullscreen(on: boolean) {
  if (fullscreen === on) return;
  fullscreen = on;
  try {
    await getCurrentWindow().setFullscreen(on);
  } catch {
    fullscreen = false;
  }
}

/** Full-screen viewer. Downloaded files play from disk; the rest stream from the site. */
export function MediaViewer({ items, index, onIndex, onClose, onPrevPost, onNextPost, onDeleted, upcoming, onOtherVersion }: Props) {
  const f = items[index];
  const open = !!f;
  // Card videos behind the viewer pause so the open file plays smoothly.
  useEffect(() => (open ? holdLoopVideos() : undefined), [open]);
  const close = () => {
    void setFullscreen(false);
    onClose();
  };
  const [isFull, setIsFull] = useState(fullscreen);
  const [showInfo, setShowInfo] = usePersistent("viewer-details", false);
  const toggleFull = () => {
    const on = !fullscreen;
    void setFullscreen(on).then(() => setIsFull(fullscreen));
  };
  // A video's own full-screen button (or double-click) becomes the
  // viewer's full screen.
  useEffect(() => {
    const onChange = () => {
      const el = document.fullscreenElement;
      if (el && el.tagName === "VIDEO") {
        void document.exitFullscreen().catch(() => {});
        void setFullscreen(true).then(() => setIsFull(fullscreen));
      }
    };
    document.addEventListener("fullscreenchange", onChange);
    document.addEventListener("webkitfullscreenchange", onChange);
    return () => {
      document.removeEventListener("fullscreenchange", onChange);
      document.removeEventListener("webkitfullscreenchange", onChange);
      // Left without Close (e.g. the post page changed): keep full screen
      // only if a viewer opens again right away.
      window.setTimeout(() => {
        if (fullscreen && !document.querySelector(".viewer")) void setFullscreen(false);
      }, 1500);
    };
  }, []);
  // Links to hosts whose page isn't the file (RedGifs) play from the
  // host's media URL until the file is downloaded.
  const resolve = !!f && f.localId == null && externalHost(f.src) === "RedGifs";
  const media = useQuery({
    queryKey: ["externalMedia", f?.src],
    queryFn: () => api.externalMedia(f!.src),
    enabled: resolve,
    staleTime: 30 * 60_000,
    retry: false,
  });
  // Files that wouldn't load (by URL): the same file is then looked up in
  // the post on the creator's other sites (by SHA-256) and shown from there.
  const [failed, setFailed] = useState<Record<string, true>>({});
  const own = resolve ? (media.data ?? null) : (f?.src ?? null);
  const ownFailed = !!f && f.localId == null && !!own && !!failed[own];
  const lookElsewhere = ownFailed && !!f.origin;
  const elsewhere = useQuery({
    queryKey: ["fileElsewhere", f?.src],
    queryFn: () => api.fileElsewhere(f!.origin!, f!.src),
    enabled: lookElsewhere,
    staleTime: 30 * 60_000,
    retry: false,
  });
  // Then: the same file on another site; then the site's lower-quality
  // streams (cum.st video variants), best first.
  const found = lookElsewhere ? (elsewhere.data ?? null) : null;
  const alt = found && !failed[found.url] ? found : null;
  const lower = ownFailed && !alt && !elsewhere.isFetching ? (f.alternates ?? []).find((a) => !failed[a.url]) ?? null : null;
  const src = alt ? alt.url : lower ? lower.url : found && failed[found.url] ? found.url : own;
  const broken = !!src && !!failed[src];
  const fail = (url: string | null) => url && setFailed((m) => (m[url] ? m : { ...m, [url]: true }));
  // A video that announces itself but never sends anything (cum.st has
  // files stored empty) shows no error: give it a while to start.
  const [started, setStarted] = useState<string | null>(null);
  // Switching to the other version of a file (V): the new video starts at
  // the time (and play/pause) the old one was at.
  const video = useRef<HTMLVideoElement>(null);
  const carry = useRef<{ time: number; paused: boolean } | null>(null);
  // Versions already shown stay loaded (hidden, paused) while this file is
  // open, so flipping back is instant. Nothing is loaded before the first
  // flip.
  const [warm, setWarm] = useState<string[]>([]);
  useEffect(() => setWarm([]), [index]);
  const flipVersion = () => {
    const v = video.current;
    carry.current = v && f?.kind === "video" ? { time: v.currentTime, paused: v.paused } : null;
    if (v && src && f?.kind === "video") {
      v.pause();
      setWarm((w) => (w.includes(src) ? w : [...w, src]));
    }
    onOtherVersion?.(index);
  };
  // Flipped to a version that's already loaded: no load event comes, so
  // carry the time over here.
  useEffect(() => {
    const v = video.current;
    const c = carry.current;
    if (!v || !src || v.readyState < 1) return;
    setStarted(src);
    if (!c) return;
    carry.current = null;
    v.currentTime = c.time;
    if (c.paused) v.pause();
    else v.play().catch(() => {});
  }, [src]);
  useEffect(() => {
    if (f?.kind !== "video" || !src || f.localId != null || started === src || failed[src]) return;
    const t = window.setTimeout(() => fail(src), 15_000);
    return () => window.clearTimeout(t);
  }, [src, started, f?.kind, f?.localId]);
  // The nearest files that aren't skipped, either way.
  let before = index - 1;
  while (before >= 0 && items[before]?.skipped) before--;
  let after = index + 1;
  while (after < items.length && items[after]?.skipped) after++;
  const atStart = before < 0;
  const atEnd = after >= items.length;
  const prev = atStart ? onPrevPost : () => onIndex(before);
  const next = atEnd ? onNextPost : () => onIndex(after);
  // The next few files (on into the next post near the end) and the one
  // before, loaded in the background so moving on shows them at once.
  const ahead: ViewerItem[] = [];
  for (let i = index + 1; i < items.length && ahead.length < AHEAD; i++) {
    if (!items[i].skipped) ahead.push(items[i]);
  }
  for (const it of upcoming ?? []) if (ahead.length < AHEAD) ahead.push(it);
  const behind: ViewerItem[] = [];
  for (let i = index - 1; i >= 0 && behind.length < BEHIND; i--) {
    if (!items[i].skipped) behind.push(items[i]);
  }
  const preload = [...ahead, ...behind].filter((it) => preloadable(it) && it.src !== f?.src);
  const canDelete = f?.localId != null && !!onDeleted;
  const remove = async () => {
    if (!f || f.localId == null || !onDeleted) return;
    if (!(await ask(`Delete “${f.name}” from disk?\n\nIt won't be downloaded again by post or bulk downloads. You can allow it again from the post page.`)))
      return;
    try {
      await api.deleteLibraryFile(f.localId);
      notify(`Deleted ${f.name}`);
      onDeleted(f);
    } catch (e) {
      notify(String(e), "err");
    }
  };
  // Backspace closes the viewer (before the page's own Backspace, and
  // before a focused video player can swallow it).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Backspace" || e.altKey || e.ctrlKey || e.metaKey) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName))) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      close();
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [onClose]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        // Esc leaves full screen first, then closes.
        if (fullscreen) {
          void setFullscreen(false).then(() => setIsFull(false));
        } else onClose();
        return;
      }
      if ((e.key === "v" || e.key === "V") && f?.version && onOtherVersion && !e.ctrlKey && !e.metaKey && !e.altKey) {
        const t = e.target as HTMLElement | null;
        if (t && ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName)) return;
        e.preventDefault();
        flipVersion();
        return;
      }
      if ((e.key === "i" || e.key === "I") && f?.details && !e.ctrlKey && !e.metaKey && !e.altKey) {
        const t = e.target as HTMLElement | null;
        if (t && ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName)) return;
        e.preventDefault();
        setShowInfo(!showInfo);
        return;
      }
      if ((e.key === "f" || e.key === "F") && !e.ctrlKey && !e.metaKey && !e.altKey) {
        const t = e.target as HTMLElement | null;
        if (t && ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName)) return;
        e.preventDefault();
        toggleFull();
        return;
      }
      if (e.key === "Delete" && canDelete && !e.repeat) {
        e.preventDefault();
        void remove();
        return;
      }
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
      // Holding an arrow doesn't run on into the next post.
      if (e.repeat && (e.key === "ArrowLeft" ? atStart : atEnd)) return;
      e.preventDefault();
      if (e.key === "ArrowRight") next?.();
      else prev?.();
    };
    // Capture phase: before a focused video player takes the arrows for seeking.
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  });
  if (!f) return null;
  return (
    <div className={`viewer${isFull ? " full" : ""}`} onClick={close}>
      <div
        className="viewer-stage"
        onClick={(e) => {
          e.stopPropagation();
          if (onEmptySpace(e)) close();
        }}
      >
        {f.kind === "video" ? (
          src &&
          (warm.includes(src) ? warm : [...warm, src]).map((s) =>
            s !== src ? (
              <video key={s} src={remote(s)} preload="auto" style={{ display: "none" }} />
            ) : (
            <video
              key={src}
              ref={video}
              src={remote(src)}
              controls
              autoPlay
              onLoadedMetadata={(e) => {
                setStarted(src);
                // The other version of a file picks up where this one was.
                const c = carry.current;
                if (c) {
                  carry.current = null;
                  e.currentTarget.currentTime = c.time;
                  if (c.paused) e.currentTarget.pause();
                }
              }}
              onError={() => fail(src)}
              controlsList="nofullscreen"
              onDoubleClick={(e) => {
                e.preventDefault();
                toggleFull();
              }}
            />
            ),
          )
        ) : f.kind === "audio" ? (
          <audio key={f.src} src={remote(f.src)} controls autoPlay />
        ) : f.kind === "image" ? (
          <Thumb key={src ?? f.src} url={src} thumbhash={f.thumbhash} direct className="viewer-img" onError={() => fail(src)} />
        ) : (
          <div className="muted">This file type can't be previewed. {f.localId != null && "Use “Open” to view it."}</div>
        )}
        {ownFailed && (elsewhere.isFetching || broken || (!alt && !lower)) && (
          <div className="viewer-note" onClick={(e) => e.stopPropagation()}>
            {elsewhere.isFetching
              ? "This file won't load from the site; looking for it on the creator's other sites…"
              : `This file won't load from the site${found ? ` or from ${SITE_LABELS[found.site]}` : f.origin ? ", none of the creator's other sites has it" : ""}${f.alternates?.length ? ", and neither do its lower-quality versions" : ""}.`}
          </div>
        )}
      </div>
      <div className="viewer-preload" aria-hidden>
        {preload.map((it) =>
          it.kind === "video" ? (
            // Only the start of a video (its header and first frames), not
            // the whole file: enough to start playing straight away.
            <video key={it.src} src={remote(it.src)} preload="metadata" muted playsInline />
          ) : (
            <img key={it.src} src={remote(it.src)} alt="" decoding="async" />
          ),
        )}
      </div>
      {showInfo && f.details && <ViewerDetails item={f.details} index={index} count={items.length} />}
      <div className="viewer-bar" onClick={(e) => e.stopPropagation()}>
        <button disabled={!prev} onClick={() => prev?.()}>
          {atStart && onPrevPost ? "‹ Newer post" : "‹ Prev"}
        </button>
        <span className="ellipsis">
          {index + 1} / {items.length} · {f.name}
          {f.skipped && <span className="badge skip-badge">skipped</span>}
          {f.version && onOtherVersion && (
            <button className="version-flip" title="Show the other version of this file (V), at the same time" onClick={flipVersion}>
              <b>{f.version.labels[f.version.showingOther ? 1 : 0]}</b> ⇄ {f.version.labels[f.version.showingOther ? 0 : 1]} (V)
            </button>
          )}
          {alt && (
            <span className="badge" title={`The site's copy won't load: shown from ${SITE_LABELS[alt.site]} (the same file)`}>
              from {SITE_LABELS[alt.site]}
            </span>
          )}
          {lower && !broken && (
            <span className="badge warn" title="The original won't load (here or on the creator's other sites): playing a lower-quality version">
              {lower.label} · lower quality
            </span>
          )}
          {f.unreachable ? (
            <span className="badge warn" title="Only Hydrus has it, and its storage and API can't be reached right now: shown from the site">
              Hydrus · not reachable right now
            </span>
          ) : f.hydrusOnly ? (
            <span className="badge ok" title="Read from Hydrus's storage">
              Hydrus
            </span>
          ) : f.localId != null || f.dest ? (
            <span className="badge ok" title={f.inHydrus ? "Also in Hydrus" : undefined}>
              {f.inHydrus ? "local · Hydrus" : "local"}
            </span>
          ) : (
            <span className="badge">streaming</span>
          )}
          {f.quality && <span className="badge warn" title="Only a lower-quality version could be downloaded">LQ {f.quality}</span>}
        </span>
        <button disabled={!next} onClick={() => next?.()}>
          {atEnd && onNextPost ? "Older post ›" : "Next ›"}
        </button>
        {f.localId != null && <button onClick={() => api.openLocalFile(f.localId!)}>Open</button>}
        {f.dest && <button onClick={() => revealItemInDir(f.dest!)}>Show in folder</button>}
        {canDelete && (
          <button className="danger" title="Delete from disk and never download it again (Delete key)" onClick={() => void remove()}>
            Delete
          </button>
        )}
        {f.details && (
          <button className={showInfo ? "on" : undefined} onClick={() => setShowInfo(!showInfo)} title="File details: hashes, sizes, dates, paths (I)">
            ⓘ Details
          </button>
        )}
        <button onClick={toggleFull} title="Full screen (F); ← → keep moving between files and posts">
          {isFull ? "Exit full screen" : "Full screen"}
        </button>
        <button onClick={close}>Close</button>
      </div>
    </div>
  );
}

/** The shown file's details, over the right side of the viewer. */
function ViewerDetails({ item, index, count }: { item: NonNullable<ViewerItem["details"]>; index: number; count: number }) {
  const q = useFileDetails(item.post);
  return (
    <aside className="viewer-details" onClick={(e) => e.stopPropagation()}>
      <div className="viewer-details-head">
        <b>File {index + 1} of {count}</b>
        <span className="muted small">← → for the others · I hides this</span>
      </div>
      {q.isError && <div className="err small">{String(q.error)}</div>}
      <FileDetailRows f={item.file} d={detailsFor(q.data, item.file)} loading={q.isLoading} />
    </aside>
  );
}

/** Whether a click in the viewer's stage landed on the dimmed space around
 *  the file rather than on the picture or video itself. A picture fills the
 *  stage and is letterboxed (object-fit: contain), so its drawn area is
 *  worked out from its natural size. */
function onEmptySpace(e: React.MouseEvent<HTMLElement>): boolean {
  const t = e.target as HTMLElement;
  if (t === e.currentTarget) return true;
  if (t instanceof HTMLImageElement) {
    if (!t.naturalWidth || !t.naturalHeight) return false;
    const box = t.getBoundingClientRect();
    const scale = Math.min(box.width / t.naturalWidth, box.height / t.naturalHeight);
    const w = t.naturalWidth * scale;
    const h = t.naturalHeight * scale;
    const x = box.left + (box.width - w) / 2;
    const y = box.top + (box.height - h) / 2;
    return e.clientX < x || e.clientX > x + w || e.clientY < y || e.clientY > y + h;
  }
  // The picture's frame before it has loaded (only its blurred placeholder).
  return t.classList.contains("viewer-img");
}
