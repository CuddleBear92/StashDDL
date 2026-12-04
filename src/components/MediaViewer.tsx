import { useEffect } from "react";
import { useQuery } from "@tanstack/react-query";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, externalHost, type MediaKind } from "../lib/api";
import { Thumb } from "./Thumb";
import { notify } from "./Toasts";
import { ask } from "../lib/ask";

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
}

/** Full-screen viewer. Downloaded files play from disk; the rest stream from the site. */
export function MediaViewer({ items, index, onIndex, onClose, onPrevPost, onNextPost, onDeleted }: Props) {
  const f = items[index];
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
  const src = resolve ? (media.data ?? null) : (f?.src ?? null);
  // The nearest files that aren't skipped, either way.
  let before = index - 1;
  while (before >= 0 && items[before]?.skipped) before--;
  let after = index + 1;
  while (after < items.length && items[after]?.skipped) after++;
  const atStart = before < 0;
  const atEnd = after >= items.length;
  const prev = atStart ? onPrevPost : () => onIndex(before);
  const next = atEnd ? onNextPost : () => onIndex(after);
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
      onClose();
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [onClose]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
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
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  if (!f) return null;
  return (
    <div className="viewer" onClick={onClose}>
      <div className="viewer-stage" onClick={(e) => e.stopPropagation()}>
        {f.kind === "video" ? (
          src && <video key={src} src={src} controls autoPlay />
        ) : f.kind === "audio" ? (
          <audio key={f.src} src={f.src} controls autoPlay />
        ) : f.kind === "image" ? (
          <Thumb key={src ?? f.src} url={src} thumbhash={f.thumbhash} direct className="viewer-img" />
        ) : (
          <div className="muted">This file type can't be previewed. {f.localId != null && "Use “Open” to view it."}</div>
        )}
      </div>
      <div className="viewer-bar" onClick={(e) => e.stopPropagation()}>
        <button disabled={!prev} onClick={() => prev?.()}>
          {atStart && onPrevPost ? "‹ Newer post" : "‹ Prev"}
        </button>
        <span className="ellipsis">
          {index + 1} / {items.length} · {f.name}
          {f.skipped && <span className="badge skip-badge">skipped</span>}
          {f.localId != null ? <span className="badge ok">local</span> : <span className="badge">streaming</span>}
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
        <button onClick={onClose}>Close</button>
      </div>
    </div>
  );
}
