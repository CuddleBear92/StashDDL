import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { thumbHashToDataURL } from "thumbhash";
import type { ExtractedListing, MediaKind } from "./api";

/** Route a remote image through the Rust disk cache (thumb:// protocol). */
export function cached(url: string | null | undefined): string | undefined {
  if (!url) return undefined;
  return convertFileSrc(url, "thumb");
}

let mediaBases: string[] = [""];

/** The URL to load a remote file from in the webview. */
export function remote(url: string): string;
export function remote(url: string | null | undefined): string | undefined;
export function remote(url: string | null | undefined): string | undefined {
  if (!url) return url ?? undefined;
  if (!/^https?:\/\//i.test(url) || mediaBases.some((base) => base && url.startsWith(`${base}/`))) return url;
  return `${mediaBases[0]}/r/${encodeURIComponent(url)}`;
}

/** A remote file always streamed through the app, which adds the
 * headers some file servers want (booru files: their own Referer). */
export function relayed(url: string): string {
  return `${mediaBases[0]}/r/${encodeURIComponent(url)}`;
}

/** A booru file its list left out, fetched from the booru when played. */
export function booruFileSrc(booru: string, postId: string): string {
  return `${mediaBases[0]}/f/${encodeURIComponent(booru)}/${encodeURIComponent(postId)}`;
}

/** Fetch the local playback server's addresses; call once before rendering. */
export async function initMediaBase(): Promise<void> {
  try {
    const bases = await invoke<string[]>("media_base");
    mediaBases = bases.length ? bases : [""];
  } catch {
    mediaBases = [""];
  }
}

/**
 * URL that streams a finished download from disk via the local media server.
 * The server listens on several ports and files are spread across them: the
 * webview keeps only a handful of connections open per port, and each playing
 * video holds one, so one port would stall the rest.
 */
export function localSrc(downloadId: number): string {
  return `${mediaBases[downloadId % mediaBases.length]}/${downloadId}`;
}

/** A library file's thumbnail: the file itself, or Hydrus's thumbnail when only Hydrus has it. */
export function thumbSrc(downloadId: number): string {
  return `${mediaBases[downloadId % mediaBases.length]}/t/${downloadId}`;
}

/** Local-only library preview: never falls back to a Hydrus request. */
export function localOnlyThumbSrc(id: number): string {
  return `${mediaBases[id % mediaBases.length]}/tl/${id}`;
}

/** Existing preview only. Home does not open or decode the original file. */
export function cachedLibraryThumb(sha: string | null): string | undefined {
  return sha && /^[0-9a-f]{64}$/i.test(sha) ? `${mediaBases[0]}/tc/${sha}` : undefined;
}

/** URL that streams a file extracted from an archive (by the archive's
 * library id and the file's path inside its folder). */
export function extractedSrc(archiveId: number, relPath: string): string {
  return `${mediaBases[archiveId % mediaBases.length]}/x/${archiveId}/${encodeURIComponent(relPath)}`;
}

export function extractedThumbSrc(archiveId: number, relPath: string): string {
  return `${mediaBases[archiveId % mediaBases.length]}/xt/${archiveId}/${encodeURIComponent(relPath)}`;
}

/** Local archive members in the same order in the folder grid and the viewer. */
export function archiveMembers(archiveId: number, listing?: ExtractedListing) {
  if (!listing) return [];
  const sep = listing.folder.includes("\\") ? "\\" : "/";
  return listing.files
    .filter((f) => !/^(?:thumbs\.db|desktop\.ini|\.ds_store)$/i.test(f.name))
    .sort((a, b) => a.relPath.localeCompare(b.relPath, undefined, { numeric: true, sensitivity: "base" }))
    .map((f) => ({
      ...f,
      item: {
        src: extractedSrc(archiveId, f.relPath),
        name: f.relPath,
        kind: kindFromName(f.name),
        extracted: { archiveId, relPath: f.relPath },
        dest: `${listing.folder}${sep}${f.relPath.split("/").join(sep)}`,
      },
    }));
}

export function kindFromName(name: string): MediaKind {
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  if (["jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "jfif"].includes(ext)) return "image";
  if (["mp4", "m4v", "webm", "mov", "mkv"].includes(ext)) return "video";
  if (["mp3", "m4a", "wav", "flac", "ogg", "opus", "aac"].includes(ext)) return "audio";
  if (ext === "pdf") return "pdf";
  return "other";
}

/** A file's kind for the viewer: standalone PDFs may be listed as other or archive. */
export function viewKind(kind: MediaKind, name: string): MediaKind {
  return (kind === "other" || kind === "archive") && /\.pdf$/i.test(name.split(/[?#]/)[0]) ? "pdf" : kind;
}

const hashCache = new Map<string, string>();

/** Decode a base64 ThumbHash into a tiny data: URL placeholder. */
export function thumbhashUrl(hash: string | null | undefined): string | undefined {
  if (!hash) return undefined;
  const hit = hashCache.get(hash);
  if (hit) return hit;
  try {
    const bytes = Uint8Array.from(atob(hash), (c) => c.charCodeAt(0));
    const url = thumbHashToDataURL(bytes);
    hashCache.set(hash, url);
    return url;
  } catch {
    return undefined;
  }
}

export function formatBytes(n: number | null | undefined): string {
  if (n == null) return "?";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(v >= 100 || i === 0 ? 0 : 1)} ${units[i]}`;
}

/** How dates are shown (Settings → Display). */
export type DateFormat = "system" | "iso" | "dmy-dot" | "dmy-slash" | "mdy" | "mon-d-y" | "d-mon-y";

export const DATE_FORMATS: [DateFormat, string][] = [
  ["system", "System default"],
  ["iso", "2026-12-06 (YYYY-MM-DD)"],
  ["dmy-dot", "06.12.2026 (DD.MM.YYYY)"],
  ["dmy-slash", "06/12/2026 (DD/MM/YYYY)"],
  ["mdy", "12/06/2026 (MM/DD/YYYY)"],
  ["mon-d-y", "Dec 6, 2026"],
  ["d-mon-y", "6 Dec 2026"],
];

let dateFormat: DateFormat = "system";

/** Set from the settings when they load or change. */
export function setDateFormat(f: DateFormat | undefined | null) {
  dateFormat = f && DATE_FORMATS.some(([k]) => k === f) ? f : "system";
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** A date in the chosen format. */
export function formatDay(d: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  const [y, m, day] = [d.getFullYear(), d.getMonth() + 1, d.getDate()];
  switch (dateFormat) {
    case "iso":
      return `${y}-${pad(m)}-${pad(day)}`;
    case "dmy-dot":
      return `${pad(day)}.${pad(m)}.${y}`;
    case "dmy-slash":
      return `${pad(day)}/${pad(m)}/${y}`;
    case "mdy":
      return `${pad(m)}/${pad(day)}/${y}`;
    case "mon-d-y":
      return `${MONTHS[m - 1]} ${day}, ${y}`;
    case "d-mon-y":
      return `${day} ${MONTHS[m - 1]} ${y}`;
    default:
      return d.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
  }
}

export function formatDate(ts: number): string {
  if (!ts) return "—";
  return formatDay(new Date(ts * 1000));
}

/** Date and time (hours and minutes) in the chosen format. */
export function formatDateTime(ts: number): string {
  if (!ts) return "—";
  const d = new Date(ts * 1000);
  return `${formatDay(d)} ${d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
}

export function formatRelative(ts: number): string {
  if (!ts) return "never";
  const diff = Date.now() / 1000 - ts;
  if (diff < 60) return "just now";
  if (diff < 3600) return `${Math.floor(diff / 60)} min ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} h ago`;
  if (diff < 86400 * 30) return `${Math.floor(diff / 86400)} d ago`;
  return formatDate(ts);
}

export function formatDuration(ms: number | null | undefined): string | null {
  if (!ms) return null;
  const s = Math.round(ms / 1000);
  const m = Math.floor(s / 60);
  const h = Math.floor(m / 60);
  const pad = (x: number) => String(x).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m % 60)}:${pad(s % 60)}` : `${m}:${pad(s % 60)}`;
}
