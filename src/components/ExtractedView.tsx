import { useEffect, useMemo, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../lib/api";
import { extractedSrc, extractedThumbSrc, formatBytes, kindFromName } from "../lib/media";
import { FileIcon } from "./FileIcon";
import { VideoStill } from "./VideoStill";
import { MediaViewer, type ViewerItem } from "./MediaViewer";

const byPath = (a: { relPath: string }, b: { relPath: string }) =>
  a.relPath.localeCompare(b.relPath, undefined, { numeric: true, sensitivity: "base" });

const housekeeping = /^(?:thumbs\.db|desktop\.ini|\.ds_store)$/i;

function ExtractedVideoPreview({ src, archiveId, relPath, name }: { src: string; archiveId: number; relPath: string; name: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!ref.current) return;
    const observer = new IntersectionObserver(([entry]) => setVisible(entry.isIntersecting));
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, []);
  return <div className="thumb extracted-thumb" ref={ref}>{visible
    ? <VideoStill src={src} extracted={{ archiveId, relPath }} />
    : <FileIcon name={name} kind="video" />}</div>;
}

/**
 * An extracted archive's files, read from disk, in a grid over the page;
 * clicking one opens it in the media viewer.
 */
export function ExtractedView({ archiveId, name, onClose }: { archiveId: number; name: string; onClose: () => void }) {
  const listing = useQuery({ queryKey: ["extracted", archiveId], queryFn: () => api.listExtracted(archiveId) });
  const [viewing, setViewing] = useState<number | null>(null);
  const files = useMemo(() => (listing.data?.files ?? []).filter(f => !housekeeping.test(f.name)).sort(byPath), [listing.data]);
  const sep = listing.data?.folder.includes("\\") ? "\\" : "/";
  const items: ViewerItem[] = files.map((f) => ({
    src: extractedSrc(archiveId, f.relPath),
    name: f.relPath,
    kind: kindFromName(f.name),
    extracted: { archiveId, relPath: f.relPath },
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
                {kind === "video" ? <ExtractedVideoPreview src={src} archiveId={archiveId} relPath={f.relPath} name={f.name} /> : <div className="thumb extracted-thumb">
                  {kind === "image" ? (
                    <img src={extractedThumbSrc(archiveId, f.relPath)} alt="" loading="lazy" draggable={false} onLoad={(e) => e.currentTarget.classList.add("loaded")} />
                  ) : (
                    <FileIcon name={f.name} kind={kind} />
                  )}
                </div>}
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
