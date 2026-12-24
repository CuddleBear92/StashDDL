import { useEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { QueryClient } from "@tanstack/react-query";
import { api, type ExtractedListing } from "../lib/api";
import { ask } from "../lib/ask";
import { refreshLibrary } from "./CreatorMenu";
import { notify } from "./Toasts";

export async function removeExtractedFile(qc: QueryClient, member: { archiveId: number; relPath: string }, blacklist: boolean) {
  const { archiveId, relPath } = member;
  const message = blacklist
    ? `Delete and blacklist “${relPath}”?\n\nIts exact file hash will be blocked on future extractions and downloads. The archive, other files and Hydrus copies are kept. You can remove the block from Blacklist.`
    : `Delete the extracted copy of “${relPath}”?\n\nThe archive and other files are kept. It may be extracted again.`;
  if (!(await ask(message))) return false;
  await api.removeExtractedMember(archiveId, relPath, blacklist);
  const queryKey = ["extracted", archiveId];
  await qc.cancelQueries({ queryKey });
  qc.setQueryData<ExtractedListing>(queryKey, (old) => old && ({
    ...old, files: old.files.filter((f) => f.relPath !== relPath),
  }));
  void qc.invalidateQueries({ queryKey });
  void qc.invalidateQueries({ queryKey: ["extractedFileDetails", archiveId, relPath] });
  refreshLibrary(qc);
  notify(blacklist ? `Deleted and blacklisted ${relPath}` : `Deleted ${relPath}`);
  return true;
}

export function ExtractedFileMenu({ x, y, name, onRemove, onClose, children }: {
  x: number; y: number; name: string; onRemove: (blacklist: boolean) => void; onClose: () => void; children?: ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const outside = (e: Event) => { if (!box.current?.contains(e.target as Node)) onClose(); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopImmediatePropagation(); onClose(); } };
    const controller = new AbortController();
    const { signal } = controller;
    window.addEventListener("pointerdown", outside, { signal });
    window.addEventListener("keydown", key, { signal, capture: true });
    window.addEventListener("blur", onClose, { signal });
    window.addEventListener("resize", onClose, { signal });
    document.addEventListener("scroll", onClose, { signal, capture: true });
    box.current?.querySelector("button")?.focus({ preventScroll: true });
    return () => controller.abort();
  }, [onClose]);
  return createPortal(<div ref={box} className="context-menu"
    style={{ left: Math.max(0, Math.min(x, window.innerWidth - 275)), top: Math.max(0, Math.min(y, window.innerHeight - 125)) }}
    onClick={(e) => e.stopPropagation()} onContextMenu={(e) => e.preventDefault()}>
    <div className="context-title ellipsis">{name}</div>
    {children}
    <button className="danger" onClick={() => { onClose(); onRemove(true); }}>Delete and blacklist…</button>
    <button onClick={() => { onClose(); onRemove(false); }}>Delete local copy only…</button>
  </div>, document.body);
}
