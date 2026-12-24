import { useEffect, useMemo, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "../lib/api";
import { archiveMembers, extractedThumbSrc, formatBytes } from "../lib/media";
import { FileIcon } from "./FileIcon";
import { VideoStill } from "./VideoStill";
import { ExtractedFileMenu, removeExtractedFile } from "./ExtractedFileMenu";
import { notify } from "./Toasts";
import { MediaViewer } from "./MediaViewer";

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
  const [menu, setMenu] = useState<{ x: number; y: number; rel: string }>();
  const qc = useQueryClient();
  const deleting = useRef(false);
  const remove = async (rel: string, blacklist: boolean) => {
    if (deleting.current) return;
    deleting.current = true;
    try { await removeExtractedFile(qc, { archiveId, relPath: rel }, blacklist); }
    catch (e) { notify(String(e), "err"); }
    finally { deleting.current = false; }
  };
  const files = useMemo(() => archiveMembers(archiveId, listing.data), [archiveId, listing.data]);
  const items = useMemo(() => files.map((f) => f.item), [files]);
  useEffect(() => {
    // Esc or Backspace closes it (before the post page takes Backspace).
    const onKey = (e: KeyboardEvent) => {
      if (viewing != null || menu || deleting.current || (e.key !== "Escape" && e.key !== "Backspace")) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [viewing, menu, onClose]);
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
              <button key={f.relPath} className={`gallery-item kind-${kind}`} onClick={() => setViewing(i)} title={f.relPath}
                onContextMenu={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  setMenu({ x: e.clientX, y: e.clientY, rel: f.relPath });
                }}>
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
      {menu && <ExtractedFileMenu x={menu.x} y={menu.y} name={menu.rel} onClose={() => setMenu(undefined)}
        onRemove={(blacklist) => void remove(menu.rel, blacklist)} />}
      {viewing != null && items[viewing] && (
        <MediaViewer items={items} index={viewing} onIndex={setViewing} onClose={() => setViewing(null)}
          onDeleted={() => setViewing(items.length > 1 ? Math.min(viewing, items.length - 2) : null)} />
      )}
    </div>
  );
}
