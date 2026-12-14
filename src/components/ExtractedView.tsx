import { useEffect, useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../lib/api";
import { extractedSrc, formatBytes, kindFromName } from "../lib/media";
import { FileIcon } from "./FileIcon";
import { VideoStill } from "./VideoStill";
import { MediaViewer, type ViewerItem } from "./MediaViewer";

const byPath = (a: { relPath: string }, b: { relPath: string }) =>
  a.relPath.localeCompare(b.relPath, undefined, { numeric: true, sensitivity: "base" });

/**
 * An extracted archive's files, read from disk, in a grid over the page;
 * clicking one opens it in the media viewer.
 */
export function ExtractedView({ archiveId, name, onClose }: { archiveId: number; name: string; onClose: () => void }) {
  const listing = useQuery({ queryKey: ["extracted", archiveId], queryFn: () => api.listExtracted(archiveId) });
  const [viewing, setViewing] = useState<number | null>(null);
  const files = useMemo(() => [...(listing.data?.files ?? [])].sort(byPath), [listing.data]);
  const sep = listing.data?.folder.includes("\\") ? "\\" : "/";
  const items: ViewerItem[] = files.map((f) => ({
    src: extractedSrc(archiveId, f.relPath),
    name: f.relPath,
    kind: kindFromName(f.name),
    dest: `${listing.data!.folder}${sep}${f.relPath.split("/").join(sep)}`,
  }));
  useEffect(() => {
    // Esc or Backspace closes it (before the post page takes Backspace).
    const onKey = (e: KeyboardEvent) => {
      if (viewing != null || (e.key !== "Escape" && e.key !== "Backspace")) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [viewing, onClose]);
  return (
    <div className="extracted-overlay" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="extracted-panel">
        <header className="row between gap">
          <div className="ellipsis">
            <b>{name}</b>{" "}
            <span className="muted small">
              {listing.data ? `· ${files.length} files, extracted` : ""}
            </span>
          </div>
          <span className="row gap">
            <button className="btn small ghost" onClick={() => api.openExtractedFolder(archiveId)}>
              Open folder
            </button>
            <button className="btn small" onClick={onClose}>
              Close
            </button>
          </span>
        </header>
        {listing.isLoading && (
          <div className="muted pad">
            <span className="spinner" /> Reading the folder…
          </div>
        )}
        {listing.isError && <div className="error">{String(listing.error)}</div>}
        <div className="gallery extracted-grid">
          {files.map((f, i) => {
            const src = items[i].src;
            const kind = items[i].kind;
            return (
              <button key={f.relPath} className={`gallery-item kind-${kind}`} onClick={() => setViewing(i)} title={f.relPath}>
                <div className="thumb extracted-thumb">
                  {kind === "image" ? (
                    <img src={src} alt="" loading="lazy" draggable={false} onLoad={(e) => e.currentTarget.classList.add("loaded")} />
                  ) : kind === "video" ? (
                    <VideoStill src={src} />
                  ) : (
                    <FileIcon name={f.name} kind={kind} />
                  )}
                </div>
                <div className="gallery-caption">
                  <span className="ellipsis">{f.relPath}</span>
                  <span className="muted small">{formatBytes(f.size)}</span>
                </div>
              </button>
            );
          })}
        </div>
      </div>
      {viewing != null && items[viewing] && (
        <MediaViewer items={items} index={viewing} onIndex={setViewing} onClose={() => setViewing(null)} />
      )}
    </div>
  );
}
