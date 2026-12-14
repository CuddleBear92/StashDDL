import { useRef, useState, type HTMLAttributes } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../lib/api";
import { copyText } from "../lib/clipboard";
import { notify } from "./Toasts";

export interface ShareItem {
  id?: number | null;
  size?: number | null;
  url?: string | null;
  page?: string | null;
}

/** Never put local paths, userinfo, share keys or signed download tokens on the drag. */
function publicUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  try {
    const url = new URL(raw);
    if (url.protocol !== "https:" || url.username || url.password || url.port ||
      !url.hostname.includes(".") || /^[\d.]+$/.test(url.hostname) ||
      /\.(localhost|local|internal|lan)$/.test(url.hostname)) return null;
    if (url.hash && !/^#\.[a-z0-9]{1,5}$/i.test(url.hash)) return null;
    if ([...url.searchParams.keys()].some((key) => !["page", "s", "id"].includes(key))) return null;
    if (url.search && !(url.pathname.endsWith("/index.php") && url.searchParams.get("page") === "post" &&
      url.searchParams.get("s") === "view" && /^\d+$/.test(url.searchParams.get("id") ?? ""))) return null;
    url.hash = "";
    return url.href;
  } catch {
    return null;
  }
}

type SharePayload = {
  items: ShareItem[];
  /** Load saved IDs (or an unknown file size) only for a share gesture. */
  lookup?: () => Promise<ShareItem[]>;
};

function useSharePayload({ items, lookup }: SharePayload) {
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, enabled: false }).data;
  const max = (settings?.dragFileLimitMb ?? 0) * 1024 * 1024 || null;
  const native = /Windows/i.test(navigator.userAgent);
  const [resolved, setResolved] = useState<ShareItem[]>();
  const loading = useRef<Promise<ShareItem[]> | null>(null);
  const candidates = resolved ?? items;
  const attachment = (item: ShareItem) =>
    native && item.id != null && (max == null || item.size == null || item.size <= max);
  const files = [...new Set(candidates.filter(attachment).map((item) => item.id!))];
  const links = [...new Set(candidates.filter((item) => !attachment(item))
    .map((item) => publicUrl(item.url) ?? publicUrl(item.page)).filter((url): url is string => !!url))];
  const unknown = items.length === 1 && items[0].id != null && items[0].size == null && max != null;
  const load = () => {
    if (resolved || loading.current || !native) return loading.current;
    const query = lookup ?? (unknown ? async () => {
      const item = items[0];
      const info = await api.libraryFileDetails(item.id!);
      return [{ ...item, size: info?.disk?.size ?? info?.library?.size ?? item.size }];
    } : null);
    if (!query) return null;
    loading.current = query().then((list) => {
      setResolved(list);
      return list;
    }).catch(() => items).finally(() => { loading.current = null; });
    return loading.current;
  };
  return { files, links, load, canNative: native && (files.length > 0 || (!!lookup && !resolved)), dragFiles: async () => {
    const next = loading.current ? (await loading.current).filter(attachment).map((p) => p.id!) : files;
    if (!next.length) return false;
    await api.dragLibraryFiles([...new Set(next)], max);
    return true;
  } };
}

function putLinks(data: DataTransfer, links: string[]) {
  data.clearData();
  data.effectAllowed = "copy";
  data.setData("text/plain", links.join("\n"));
  data.setData("text/uri-list", links.join("\r\n"));
}

function isCardSurface(card: HTMLDivElement, target: EventTarget) {
  if (!(target instanceof Element) || !card.contains(target)) return false;
  const action = target.closest("a, button, input, textarea, select, [contenteditable], [role='button']");
  return !action || action.matches(".post-cover, .post-title");
}

/** Drag the card, not its creator links, context menu or action buttons. */
export function ShareCard({ items, lookup, onClick, ...props }: SharePayload & HTMLAttributes<HTMLDivElement>) {
  const { canNative, links, load, dragFiles } = useSharePayload({ items, lookup });
  const down = useRef<{ x: number; y: number; id: number; target: Element } | null>(null);
  const moved = useRef(false);
  const dragLinks = !canNative && links.length > 0;
  return <div {...props}
    draggable={dragLinks}
    onPointerDown={(e) => {
      if (e.button !== 0) return;
      moved.current = false;
      if (!canNative || e.pointerType !== "mouse" || !isCardSurface(e.currentTarget, e.target)) return;
      const target = e.target as Element;
      down.current = { x: e.clientX, y: e.clientY, id: e.pointerId, target };
      target.setPointerCapture(e.pointerId);
      void load();
    }}
    onPointerMove={(e) => {
      const at = down.current;
      if (!at || at.id !== e.pointerId || !(e.buttons & 1) || Math.hypot(e.clientX - at.x, e.clientY - at.y) < 6) return;
      down.current = null;
      moved.current = true;
      if (at.target.hasPointerCapture(e.pointerId)) at.target.releasePointerCapture(e.pointerId);
      void dragFiles().then((sent) => {
        if (!sent) notify(links.length ? "No saved files under the drag limit. Drag again to share the public link." : "No saved files under the drag limit.");
      }).catch((err) => notify(String(err), "err"));
    }}
    onPointerUp={() => { down.current = null; }}
    onPointerCancel={() => { down.current = null; }}
    onLostPointerCapture={() => { down.current = null; }}
    onDragStart={(e) => {
      if (!dragLinks || !isCardSurface(e.currentTarget, e.target)) {
        e.preventDefault();
        return;
      }
      putLinks(e.dataTransfer, links);
    }}
    onClickCapture={(e) => {
      if (!moved.current || e.detail === 0) return;
      moved.current = false;
      e.preventDefault();
      e.stopPropagation();
    }}
    onClick={(e) => {
      if (isCardSurface(e.currentTarget, e.target)) onClick?.(e);
    }}
  />;
}

export function ShareDrag({ items, lookup, compact = false }: SharePayload & { compact?: boolean }) {
  const { files, links, load, canNative, dragFiles } = useSharePayload({ items, lookup });
  const start = useRef<{ x: number; y: number } | null>(null);
  const label = files.length > 1 ? `Drag ${files.length} files` : files.length === 1 ? "Drag file" : "Drag saved files";
  return (
    <span className={`share-drag row gap-xs${compact ? " compact" : ""}`}>
      {canNative && (
        <button
          type="button" className="btn ghost small share-drag-file" aria-label={label}
          title={`${label} to copy to another app`}
          onPointerEnter={() => void load()}
          onFocus={() => void load()}
          onPointerDown={(e) => {
            if (e.button !== 0 || e.pointerType !== "mouse") return;
            void load();
            start.current = { x: e.clientX, y: e.clientY };
            e.currentTarget.setPointerCapture(e.pointerId);
          }}
          onPointerMove={(e) => {
            const at = start.current;
            if (!at || !(e.buttons & 1) || Math.hypot(e.clientX - at.x, e.clientY - at.y) < 6) return;
            start.current = null;
            e.currentTarget.releasePointerCapture(e.pointerId);
            void dragFiles().then((sent) => {
              if (!sent) notify("No saved files under the drag limit. Use Drag link if available.");
            }).catch((err) => notify(String(err), "err"));
          }}
          onLostPointerCapture={() => { start.current = null; }}
        >{compact ? "↗" : label}</button>
      )}
      {!!links.length && (
        <a className="btn ghost small share-drag-link" href={links[0]} draggable
          aria-label={links.length === 1 ? "Drag link" : `Drag ${links.length} links`}
          title="Drag public links instead of attachments; click to copy them"
          onClick={(e) => {
            e.preventDefault();
            void copyText(links.join("\n")).then(() => notify(links.length === 1 ? "Link copied" : "Links copied"));
          }}
          onDragStart={(e) => putLinks(e.dataTransfer, links)}
        >{compact ? "🔗" : links.length === 1 ? "Drag link" : `Drag ${links.length} links`}</a>
      )}
    </span>
  );
}
