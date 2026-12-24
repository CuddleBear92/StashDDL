import { useEffect } from "react";
import { createPortal } from "react-dom";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, type MediaFile, type SiteId } from "../lib/api";
import { ask } from "../lib/ask";
import { notify } from "./Toasts";

export const confirmNeverDownload = (name: string) => ask(
  `Never download “${name}”?

This file will be blocked in the post. If its hash is known, that exact file is also blocked elsewhere.`,
);

export const canDownloadAndExtract = (file: MediaFile) => !file.previewOnly
  && /\.(zip|7z|rar)$/i.test(file.name) && !/\.part\d+\.rar$/i.test(file.name);

export interface FileBlockMenuState {
  x: number;
  y: number;
  /** Every source of the file (other hosts' copies too). */
  files: MediaFile[];
  /** Blocked or deleted by you already: offers allowing it again. */
  blocked: boolean;
  /** The file is downloaded: blocking deletes it from disk too. */
  localId?: number;
  localPath?: string;
  sha256?: string | null;
  downloadUrls?: string[];
  multipart?: string;
}

/** Right-click menu for a post attachment. */
export function FileBlockMenu({
  at,
  post,
  onClose,
  onChanged,
  onAllow,
  onDownload,
  onDownloadAndExtract,
}: {
  at: FileBlockMenuState;
  post: { site: SiteId; service: string; creatorId: string; id: string };
  onClose: () => void;
  onChanged: () => void;
  onAllow: (url: string, name: string) => void;
  onDownload?: (urls: string[]) => void;
  onDownloadAndExtract?: (url: string) => void;
}) {
  useEffect(() => {
    const close = () => onClose();
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("click", close);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    window.addEventListener("keydown", onKey);
    document.addEventListener("scroll", close, true);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
      window.removeEventListener("keydown", onKey);
      document.removeEventListener("scroll", close, true);
    };
  }, [onClose]);
  const f = at.files[0];
  const urls = at.downloadUrls ?? [];
  const multi = urls.length > 1;
  const archive = !at.multipart && urls.length === 1 && at.localId == null && !at.blocked
    && at.files.find((file) => file.url === urls[0] && canDownloadAndExtract(file));
  const block = async () => {
    onClose();
    if (
      !(await ask(
        `Never download “${f.name}”?\n\n${at.localId != null ? "It's deleted from disk and blocked" : "It's blocked"} by its hash, so it isn't downloaded from this or any other post, creator or site. The Blacklist page lists it, where you can remove it.`,
      ))
    )
      return;
    try {
      for (const s of at.files)
        await api.blockFile(post.site, post.service, post.creatorId, post.id, s.url, s.name, s.sha256 ?? at.sha256);
      if (at.localId != null) await api.deleteLibraryFile(at.localId);
      notify(`“${f.name}” won't be downloaded`);
      onChanged();
    } catch (e) {
      notify(String(e), "err");
    }
  };
  return createPortal(
    <div
      className="context-menu"
      style={{ left: Math.min(at.x, window.innerWidth - 250), top: Math.min(at.y, window.innerHeight - (archive && onDownloadAndExtract ? 156 : 120)) }}
      onClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.preventDefault()}
    >
      <div className="context-title ellipsis">{at.multipart ?? (multi ? `${urls.length} files selected` : f.name)}</div>
      {onDownload && urls.length > 0 && (
        <button onClick={() => { onClose(); onDownload(urls); }}>
          {at.multipart ? `Download ${urls.length} missing part${urls.length === 1 ? "" : "s"}` : multi ? `Download ${urls.length} selected files` : "Download this file"}
        </button>
      )}
      {archive && onDownloadAndExtract && (
        <button onClick={() => { onClose(); onDownloadAndExtract(archive.url); }}>
          Download and extract
        </button>
      )}
      {!multi && at.localPath && (
        <button onClick={() => {
          onClose();
          revealItemInDir(at.localPath!).catch((e) => notify(String(e), "err"));
        }}>Show in folder</button>
      )}
      {!at.multipart && !multi && (at.blocked ? (
        <button
          onClick={() => {
            onClose();
            onAllow(f.url, f.name);
          }}
        >
          Allow download again
        </button>
      ) : (
        <button className="danger" onClick={() => void block()}>
          {at.localId != null ? "Delete and never download this file…" : "Never download this file…"}
        </button>
      ))}
    </div>,
    document.body,
  );
}
