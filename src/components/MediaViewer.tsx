import { useEffect } from "react";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, type MediaKind } from "../lib/api";
import { Thumb } from "./Thumb";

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
}

/** Full-screen viewer. Downloaded files play from disk; the rest stream from the site. */
export function MediaViewer({ items, index, onIndex, onClose, onPrevPost, onNextPost }: Props) {
  const f = items[index];
  const atStart = index <= 0;
  const atEnd = index >= items.length - 1;
  const prev = atStart ? onPrevPost : () => onIndex(index - 1);
  const next = atEnd ? onNextPost : () => onIndex(index + 1);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
      // Holding an arrow doesn't run on into the next post.
      if (e.repeat && (e.key === "ArrowLeft" ? atStart : atEnd)) return;
      e.preventDefault();
      if (e.key === "ArrowRight") next?.();
      else prev?.();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [atStart, atEnd, next, prev, onClose]);
  if (!f) return null;
  return (
    <div className="viewer" onClick={onClose}>
      <div className="viewer-stage" onClick={(e) => e.stopPropagation()}>
        {f.kind === "video" ? (
          <video key={f.src} src={f.src} controls autoPlay />
        ) : f.kind === "audio" ? (
          <audio key={f.src} src={f.src} controls autoPlay />
        ) : f.kind === "image" ? (
          <Thumb key={f.src} url={f.src} thumbhash={f.thumbhash} direct className="viewer-img" />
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
          {f.localId != null ? <span className="badge ok">local</span> : <span className="badge">streaming</span>}
          {f.quality && <span className="badge warn" title="Only a lower-quality version could be downloaded">LQ {f.quality}</span>}
        </span>
        <button disabled={!next} onClick={() => next?.()}>
          {atEnd && onNextPost ? "Older post ›" : "Next ›"}
        </button>
        {f.localId != null && <button onClick={() => api.openLocalFile(f.localId!)}>Open</button>}
        {f.dest && <button onClick={() => revealItemInDir(f.dest!)}>Show in folder</button>}
        <button onClick={onClose}>Close</button>
      </div>
    </div>
  );
}
